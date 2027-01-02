#![forbid(clippy::wildcard_enum_match_arm)]

//! RFC 6455 WebSocket JSON text-frame transport with `TCP_NODELAY`, hard frame
//! size enforcement, binary-frame refusal, and Ping/Pong keepalive handling.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::{CapacityError, Error as WsError};
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_tungstenite::tungstenite::http::{HeaderValue, header::ORIGIN};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig as TungsteniteConfig;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, accept_async_with_config, connect_async_with_config,
};

use crate::error::TransportError;
use crate::limits::{DEFAULT_WS_PING_INTERVAL, FrameLimits, configure_tcp_nodelay};
use crate::traits::AsyncTransport;

/// Configuration for [`WebSocketTransport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebSocketConfig {
    /// Directional hard frame byte caps.
    pub limits: FrameLimits,
    /// Optional keepalive ping interval (`Some(15s)` by default).
    pub ping_interval: Option<Duration>,
}

impl WebSocketConfig {
    /// Client-side defaults for a remote Bot connecting to `table-server`.
    #[must_use]
    pub const fn bot_client() -> Self {
        Self {
            limits: FrameLimits::bot_to_server(),
            ping_interval: Some(DEFAULT_WS_PING_INTERVAL),
        }
    }

    /// Server-side defaults for `table-server` serving a remote Bot.
    #[must_use]
    pub const fn server_peer() -> Self {
        Self {
            limits: FrameLimits::server_to_bot(),
            ping_interval: Some(DEFAULT_WS_PING_INTERVAL),
        }
    }

    /// Builds the underlying `tungstenite` configuration enforcing
    /// `max_message_size` and `max_frame_size`.
    #[must_use]
    pub fn to_tungstenite_config(self) -> TungsteniteConfig {
        let mut cfg = TungsteniteConfig::default();
        cfg.max_message_size = Some(self.limits.max_read_bytes);
        cfg.max_frame_size = Some(self.limits.max_read_bytes);
        cfg
    }
}

/// Framed RFC 6455 WebSocket JSON text-frame transport.
pub struct WebSocketTransport<S> {
    stream: WebSocketStream<S>,
    config: WebSocketConfig,
}

impl WebSocketTransport<MaybeTlsStream<TcpStream>> {
    /// Connect to a ws or wss endpoint using the system trust store for TLS.
    /// Send the endpoint origin on the upgrade and authenticate the seat only
    /// after the handshake. Keep `TCP_NODELAY` and both directional frame caps.
    ///
    /// # Errors
    /// Returns a transport error for an invalid URL or a failed handshake.
    pub async fn connect(url: &str, config: WebSocketConfig) -> Result<Self, TransportError> {
        let request = client_request(url)?;
        let (stream, _) =
            connect_async_with_config(request, Some(config.to_tungstenite_config()), true)
                .await
                .map_err(|err| map_ws_error(err, config.limits.max_read_bytes))?;
        Ok(Self { stream, config })
    }
}

impl WebSocketTransport<TcpStream> {
    /// Accepts an incoming WebSocket connection on `stream` after enabling
    /// `TCP_NODELAY = true` and enforcing frame limits.
    ///
    /// # Errors
    /// Returns [`TransportError::Io`] or [`TransportError::WebSocket`] on
    /// socket or handshake failure.
    pub async fn accept(
        stream: TcpStream,
        config: WebSocketConfig,
    ) -> Result<Self, TransportError> {
        configure_tcp_nodelay(&stream)?;
        let ws_cfg = config.to_tungstenite_config();
        let ws_stream = accept_async_with_config(stream, Some(ws_cfg))
            .await
            .map_err(|err| map_ws_error(err, config.limits.max_read_bytes))?;
        Ok(Self {
            stream: ws_stream,
            config,
        })
    }
}

impl<S> WebSocketTransport<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    /// Wraps an already-upgraded [`WebSocketStream`].
    #[must_use]
    pub const fn from_stream(stream: WebSocketStream<S>, config: WebSocketConfig) -> Self {
        Self { stream, config }
    }

    /// Returns the active [`WebSocketConfig`].
    #[must_use]
    pub const fn config(&self) -> WebSocketConfig {
        self.config
    }

    /// Sends a WebSocket `Ping` keepalive frame.
    ///
    /// # Errors
    /// Returns [`TransportError::WebSocket`] if writing fails.
    pub async fn send_ping(&mut self, payload: Vec<u8>) -> Result<(), TransportError> {
        self.stream
            .send(Message::Ping(payload.into()))
            .await
            .map_err(|err| map_ws_error(err, self.config.limits.max_read_bytes))
    }

    /// Sends a graceful WebSocket `Close` frame.
    ///
    /// # Errors
    /// Returns [`TransportError::WebSocket`] if closing fails.
    pub async fn close(&mut self) -> Result<(), TransportError> {
        self.stream
            .close(None)
            .await
            .map_err(|err| map_ws_error(err, self.config.limits.max_read_bytes))
    }
}

impl<S> AsyncTransport for WebSocketTransport<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    async fn send_json<T: Serialize + Sync>(&mut self, msg: &T) -> Result<(), TransportError> {
        let json = serde_json::to_string(msg)?;
        if json.len() > self.config.limits.max_write_bytes {
            return Err(TransportError::FrameTooLarge {
                actual: json.len(),
                limit: self.config.limits.max_write_bytes,
            });
        }
        self.stream
            .send(Message::text(json))
            .await
            .map_err(|err| map_ws_error(err, self.config.limits.max_read_bytes))
    }

    async fn recv_json<T: DeserializeOwned>(&mut self) -> Result<T, TransportError> {
        loop {
            let next = self.stream.next().await;
            let Some(item) = next else {
                return Err(TransportError::Eof);
            };
            let msg = item.map_err(|err| map_ws_error(err, self.config.limits.max_read_bytes))?;
            match msg {
                Message::Text(text) => {
                    if text.len() > self.config.limits.max_read_bytes {
                        return Err(TransportError::FrameTooLarge {
                            actual: text.len(),
                            limit: self.config.limits.max_read_bytes,
                        });
                    }
                    return Ok(serde_json::from_str(text.as_str())?);
                }
                Message::Binary(_) => {
                    return Err(TransportError::UnsupportedFrameType { kind: "binary" });
                }
                Message::Ping(payload) => {
                    self.stream
                        .send(Message::Pong(payload))
                        .await
                        .map_err(|err| map_ws_error(err, self.config.limits.max_read_bytes))?;
                }
                Message::Pong(_) | Message::Frame(_) => {}
                Message::Close(_) => return Err(TransportError::Eof),
            }
        }
    }
}

fn client_request(url: &str) -> Result<Request, TransportError> {
    let invalid = || TransportError::InvalidFrame("invalid table WebSocket URL".into());
    let mut request = url.into_client_request().map_err(|_| invalid())?;
    let uri = request.uri();
    let (scheme, default_port) = match uri.scheme_str() {
        Some("ws") => ("http", 80),
        Some("wss") => ("https", 443),
        Some(_) | None => return Err(invalid()),
    };
    let authority = uri.authority().ok_or_else(invalid)?;
    if authority.as_str().contains('@') || authority.host().is_empty() {
        return Err(invalid());
    }
    let host = authority.host().to_ascii_lowercase();
    let origin = match authority.port_u16() {
        Some(port) if port != default_port => format!("{scheme}://{host}:{port}"),
        Some(_) | None => format!("{scheme}://{host}"),
    };
    request.headers_mut().insert(
        ORIGIN,
        HeaderValue::from_str(&origin).map_err(|_| invalid())?,
    );
    Ok(request)
}

fn map_ws_error(err: WsError, max_read_bytes: usize) -> TransportError {
    match err {
        WsError::Capacity(CapacityError::MessageTooLong { size, max_size }) => {
            TransportError::FrameTooLarge {
                actual: size,
                limit: max_size.min(max_read_bytes),
            }
        }
        WsError::ConnectionClosed | WsError::AlreadyClosed => TransportError::Eof,
        WsError::Io(io_err) => TransportError::Io(io_err),
        WsError::Capacity(_)
        | WsError::Protocol(_)
        | WsError::WriteBufferFull(_)
        | WsError::Utf8(_)
        | WsError::AttackAttempt
        | WsError::Url(_)
        | WsError::Http(_)
        | WsError::HttpFormat(_)
        | WsError::Tls(_) => TransportError::WebSocket(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use magic_table_proto::{ClientToServerMessage, ServerToClientMessage};
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn table_origins_include_only_the_normalized_scheme_host_and_port() {
        for (url, origin) in [
            ("ws://localhost:8888/table", "http://localhost:8888"),
            ("ws://localhost:80/", "http://localhost"),
            ("wss://EXAMPLE.test:443/a?b", "https://example.test"),
            ("wss://[::1]:8443/ws", "https://[::1]:8443"),
        ] {
            assert_eq!(client_request(url).unwrap().headers()[ORIGIN], origin);
        }
        assert!(client_request("https://example.test/").is_err());
        assert!(client_request("ws://user@example.test/").is_err());
    }

    #[tokio::test]
    async fn websocket_transport_roundtrips_handles_ping_and_rejects_oversized_and_binary() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let url = format!("ws://{addr}/v1/tables/t1/ws");

        let server_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.expect("accept tcp");
            let mut ws = WebSocketTransport::accept(
                tcp,
                WebSocketConfig {
                    limits: FrameLimits::new(128, 1024),
                    ping_interval: None,
                },
            )
            .await
            .expect("accept ws");

            // Send a WS Ping first, then read client JSON message.
            ws.send_ping(b"hb".to_vec()).await.expect("send ping");
            let msg: ClientToServerMessage = ws.recv_json().await.expect("recv ping msg");
            assert_eq!(msg, ClientToServerMessage::Ping { nonce: 11 });

            ws.send_json(&ServerToClientMessage::Pong { nonce: 11 })
                .await
                .expect("send pong msg");

            // Next frame from client is oversized (> 128 bytes) -> must fail cleanly.
            let err = ws
                .recv_json::<ClientToServerMessage>()
                .await
                .expect_err("oversized WS frame must fail");
            assert!(matches!(err, TransportError::FrameTooLarge { .. }));
        });

        let mut client = WebSocketTransport::connect(
            &url,
            WebSocketConfig {
                limits: FrameLimits::new(1024, 1024),
                ping_interval: None,
            },
        )
        .await
        .expect("connect ws");

        client
            .send_json(&ClientToServerMessage::Ping { nonce: 11 })
            .await
            .expect("send ping");
        let reply: ServerToClientMessage = client.recv_json().await.expect("recv pong");
        assert_eq!(reply, ServerToClientMessage::Pong { nonce: 11 });

        client
            .send_json(&ClientToServerMessage::RequestResync {
                game_id: "x".repeat(256),
            })
            .await
            .expect("send oversized to server");

        server_task.await.expect("server task");
    }

    #[tokio::test]
    async fn websocket_transport_rejects_binary_frames() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let url = format!("ws://{addr}/ws");

        let server_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.expect("accept");
            let mut ws = WebSocketTransport::accept(tcp, WebSocketConfig::server_peer())
                .await
                .expect("accept ws");
            let err = ws
                .recv_json::<ClientToServerMessage>()
                .await
                .expect_err("binary frame must be rejected");
            assert!(matches!(
                err,
                TransportError::UnsupportedFrameType { kind: "binary" }
            ));
        });

        let tcp = TcpStream::connect(addr).await.expect("tcp connect");
        let (mut raw_ws, _) = tokio_tungstenite::client_async_with_config(&url, tcp, None)
            .await
            .expect("ws connect");
        raw_ws
            .send(Message::binary(vec![1, 2, 3, 4]))
            .await
            .expect("send binary");

        server_task.await.expect("server task");
    }
}
