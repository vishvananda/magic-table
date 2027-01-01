#![forbid(clippy::wildcard_enum_match_arm)]

//! TCP listener (`TCP_NODELAY`) and lifecycle wrapper for [`TableServer`].

use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use magic_table_proto::{
    HostToRunnerMessage, PROTOCOL_MINOR, PROTOCOL_VERSION, RunnerToHostMessage,
};
use magic_table_transport::configure_tcp_nodelay;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{RwLock, Semaphore, oneshot};
use tokio::task::JoinHandle;

use crate::api::{AppState, build_router};
use crate::config::ServerConfig;
use crate::error::ServerError;

/// `axum::serve::Listener` wrapper enforcing `TCP_NODELAY = true` on every
/// accepted TCP socket (`design/spec.md` §1.1 & §4.3).
struct NoDelayListener {
    inner: TcpListener,
}

impl axum::serve::Listener for NoDelayListener {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, addr)) => {
                    let _ = configure_tcp_nodelay(&stream);
                    return (stream, addr);
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// Handle to a running HTTP + WebSocket [`TableServer`] instance.
pub struct RunningServer {
    local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: JoinHandle<Result<(), io::Error>>,
}

impl RunningServer {
    /// Bound socket address (especially useful when started on `127.0.0.1:0`).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Formats the `ws://` WebSocket endpoint URL for `table_id`.
    #[must_use]
    pub fn ws_url(&self, table_id: &str) -> String {
        format!("ws://{}/v1/tables/{table_id}/ws", self.local_addr)
    }

    /// Gracefully shuts down the HTTP/WebSocket listener and awaits completion.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = self.join_handle.await;
    }
}

/// Online `magic-table/v1` HTTP + WebSocket server entrypoint.
pub struct TableServer;

impl TableServer {
    /// Probes the configured Host backend (`hello`), binds the TCP listener
    /// with `TCP_NODELAY`, and spawns the Axum server task.
    ///
    /// # Errors
    /// Returns [`ServerError`] if the Host backend fails its `hello` probe or
    /// TCP binding fails.
    pub async fn start(config: ServerConfig) -> Result<RunningServer, ServerError> {
        if config.max_concurrent_host_steps == 0 {
            return Err(ServerError::InvalidConfig(
                "max_concurrent_host_steps must be >= 1".to_owned(),
            ));
        }

        // Probe host capabilities off the async thread before accepting traffic.
        let probe_backend = config.host_backend.clone();
        let host_capabilities = tokio::task::spawn_blocking(move || {
            let mut host = probe_backend.create_host()?;
            let reply = host.request(RunnerToHostMessage::Hello {
                protocol: PROTOCOL_VERSION.to_owned(),
                minor: PROTOCOL_MINOR,
            })?;
            match reply {
                HostToRunnerMessage::HelloHostAck { capabilities, .. } => Ok(capabilities),
                other @ (HostToRunnerMessage::ValidateDeckResult { .. }
                | HostToRunnerMessage::StepResult { .. }
                | HostToRunnerMessage::StepRejected { .. }
                | HostToRunnerMessage::GameClosed { .. }) => {
                    Err(magic_table_runner::RunnerError::UnexpectedMessage(format!(
                        "expected hello_host_ack from host probe, got {other:?}"
                    )))
                }
            }
        })
        .await
        .map_err(|e| ServerError::TaskJoin(e.to_string()))??;

        let listener = TcpListener::bind(config.bind_addr).await?;
        let local_addr = listener.local_addr()?;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        let token_salt = magic_table_runner::splitmix64(
            nanos ^ u64::from(std::process::id()) ^ u64::from(local_addr.port()),
        );

        let state = AppState {
            host_semaphore: Arc::new(Semaphore::new(config.max_concurrent_host_steps)),
            config: Arc::new(config),
            host_capabilities,
            tables: Arc::new(RwLock::new(BTreeMap::new())),
            counter: Arc::new(AtomicU64::new(0)),
            token_salt,
        };

        let router = build_router(state);
        let nodelay_listener = NoDelayListener { inner: listener };
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let join_handle = tokio::spawn(async move {
            axum::serve(nodelay_listener, router)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
        });

        Ok(RunningServer {
            local_addr,
            shutdown_tx: Some(shutdown_tx),
            join_handle,
        })
    }
}
