#![forbid(clippy::wildcard_enum_match_arm)]

//! OOM-safe bounded NDJSON transports for local stdio and subprocess pipes.

use std::io::{self, BufRead, BufReader, BufWriter, Stdin, Stdout, Write};

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::TransportError;
use crate::limits::FrameLimits;
use crate::traits::{AsyncTransport, SyncTransport};

/// Synchronous single-line NDJSON transport over any [`BufRead`] and [`Write`].
///
/// Enforces [`FrameLimits`] during reading before allocating unbounded buffers
/// so an oversized line fails cleanly with [`TransportError::FrameTooLarge`]
/// without risking OOM.
pub struct StdioNdjsonTransport<R, W> {
    reader: R,
    writer: W,
    limits: FrameLimits,
    read_buf: Vec<u8>,
    write_buf: Vec<u8>,
}

impl<R, W> StdioNdjsonTransport<R, W> {
    /// Creates a new bounded NDJSON transport with explicit directional limits.
    #[must_use]
    pub fn new(reader: R, writer: W, limits: FrameLimits) -> Self {
        Self {
            reader,
            writer,
            limits,
            read_buf: Vec::with_capacity(4096),
            write_buf: Vec::with_capacity(4096),
        }
    }

    /// Returns the active [`FrameLimits`].
    #[must_use]
    pub const fn limits(&self) -> FrameLimits {
        self.limits
    }

    /// Updates the directional [`FrameLimits`] (e.g., after completing handshake).
    pub fn set_limits(&mut self, limits: FrameLimits) {
        self.limits = limits;
    }

    /// Deconstructs the transport back into its underlying reader and writer.
    #[must_use]
    pub fn into_inner(self) -> (R, W) {
        (self.reader, self.writer)
    }
}

impl StdioNdjsonTransport<BufReader<Stdin>, BufWriter<Stdout>> {
    /// Constructs a buffered NDJSON transport over the process's `stdin`/`stdout`.
    #[must_use]
    pub fn from_process_stdio(limits: FrameLimits) -> Self {
        Self::new(
            BufReader::new(io::stdin()),
            BufWriter::new(io::stdout()),
            limits,
        )
    }
}

impl<R: BufRead, W: Write> SyncTransport for StdioNdjsonTransport<R, W> {
    fn send_json<T: Serialize>(&mut self, msg: &T) -> Result<(), TransportError> {
        self.write_buf.clear();
        serde_json::to_writer(&mut self.write_buf, msg)?;
        if self.write_buf.len() > self.limits.max_write_bytes {
            return Err(TransportError::FrameTooLarge {
                actual: self.write_buf.len(),
                limit: self.limits.max_write_bytes,
            });
        }
        if self.write_buf.contains(&b'\n') {
            return Err(TransportError::InvalidFrame(
                "serialized NDJSON frame unexpectedly contained newline".to_owned(),
            ));
        }
        self.write_buf.push(b'\n');
        self.writer.write_all(&self.write_buf)?;
        self.writer.flush()?;
        Ok(())
    }

    fn recv_json<T: DeserializeOwned>(&mut self) -> Result<T, TransportError> {
        read_bounded_line_sync(
            &mut self.reader,
            self.limits.max_read_bytes,
            &mut self.read_buf,
        )?;
        let payload = strip_crlf(&self.read_buf);
        if payload.is_empty() {
            return Err(TransportError::InvalidFrame(
                "empty NDJSON frame".to_owned(),
            ));
        }
        Ok(serde_json::from_slice(payload)?)
    }
}

/// Asynchronous single-line NDJSON transport over Tokio [`AsyncBufRead`] and
/// [`AsyncWrite`].
pub struct AsyncNdjsonTransport<R, W> {
    reader: R,
    writer: W,
    limits: FrameLimits,
    read_buf: Vec<u8>,
    write_buf: Vec<u8>,
}

impl<R, W> AsyncNdjsonTransport<R, W> {
    /// Creates a new async bounded NDJSON transport.
    #[must_use]
    pub fn new(reader: R, writer: W, limits: FrameLimits) -> Self {
        Self {
            reader,
            writer,
            limits,
            read_buf: Vec::with_capacity(4096),
            write_buf: Vec::with_capacity(4096),
        }
    }

    /// Returns the active [`FrameLimits`].
    #[must_use]
    pub const fn limits(&self) -> FrameLimits {
        self.limits
    }

    /// Updates directional [`FrameLimits`].
    pub fn set_limits(&mut self, limits: FrameLimits) {
        self.limits = limits;
    }
}

impl<R, W> AsyncTransport for AsyncNdjsonTransport<R, W>
where
    R: AsyncBufRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    async fn send_json<T: Serialize + Sync>(&mut self, msg: &T) -> Result<(), TransportError> {
        self.write_buf.clear();
        serde_json::to_writer(&mut self.write_buf, msg)?;
        if self.write_buf.len() > self.limits.max_write_bytes {
            return Err(TransportError::FrameTooLarge {
                actual: self.write_buf.len(),
                limit: self.limits.max_write_bytes,
            });
        }
        if self.write_buf.contains(&b'\n') {
            return Err(TransportError::InvalidFrame(
                "serialized NDJSON frame unexpectedly contained newline".to_owned(),
            ));
        }
        self.write_buf.push(b'\n');
        self.writer.write_all(&self.write_buf).await?;
        self.writer.flush().await?;
        Ok(())
    }

    async fn recv_json<T: DeserializeOwned>(&mut self) -> Result<T, TransportError> {
        read_bounded_line_async(
            &mut self.reader,
            self.limits.max_read_bytes,
            &mut self.read_buf,
        )
        .await?;
        let payload = strip_crlf(&self.read_buf);
        if payload.is_empty() {
            return Err(TransportError::InvalidFrame(
                "empty NDJSON frame".to_owned(),
            ));
        }
        Ok(serde_json::from_slice(payload)?)
    }
}

fn strip_crlf(bytes: &[u8]) -> &[u8] {
    let without_lf = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    without_lf.strip_suffix(b"\r").unwrap_or(without_lf)
}

/// Reads at most `max_bytes` payload bytes up to `b'\n'` without allocating
/// beyond `max_bytes + 2`. If the line exceeds `max_bytes`, drains until `\n`
/// or EOF while discarding bytes and returns [`TransportError::FrameTooLarge`].
fn read_bounded_line_sync<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
    out: &mut Vec<u8>,
) -> Result<(), TransportError> {
    out.clear();
    let mut total_seen: usize = 0;
    let mut exceeded = false;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if exceeded {
                return Err(TransportError::FrameTooLarge {
                    actual: total_seen,
                    limit: max_bytes,
                });
            }
            if out.is_empty() {
                return Err(TransportError::Eof);
            }
            return Ok(());
        }

        let (chunk, found_newline) = match available.iter().position(|&b| b == b'\n') {
            Some(pos) => (&available[..=pos], true),
            None => (available, false),
        };
        let chunk_len = chunk.len();
        let payload_len = if found_newline {
            let trimmed = strip_crlf(chunk);
            trimmed.len()
        } else {
            chunk_len
        };

        total_seen = total_seen.saturating_add(payload_len);
        if !exceeded {
            if total_seen > max_bytes {
                exceeded = true;
                out.clear();
            } else {
                out.extend_from_slice(chunk);
            }
        }
        reader.consume(chunk_len);

        if found_newline {
            if exceeded {
                return Err(TransportError::FrameTooLarge {
                    actual: total_seen,
                    limit: max_bytes,
                });
            }
            return Ok(());
        }
    }
}

async fn read_bounded_line_async<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
    out: &mut Vec<u8>,
) -> Result<(), TransportError> {
    out.clear();
    let mut total_seen: usize = 0;
    let mut exceeded = false;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if exceeded {
                return Err(TransportError::FrameTooLarge {
                    actual: total_seen,
                    limit: max_bytes,
                });
            }
            if out.is_empty() {
                return Err(TransportError::Eof);
            }
            return Ok(());
        }

        let (chunk_len, found_newline, payload_len) =
            match available.iter().position(|&b| b == b'\n') {
                Some(pos) => {
                    let slice = &available[..=pos];
                    (pos + 1, true, strip_crlf(slice).len())
                }
                None => (available.len(), false, available.len()),
            };

        total_seen = total_seen.saturating_add(payload_len);
        if !exceeded {
            if total_seen > max_bytes {
                exceeded = true;
                out.clear();
            } else {
                out.extend_from_slice(&available[..chunk_len]);
            }
        }
        reader.consume(chunk_len);

        if found_newline {
            if exceeded {
                return Err(TransportError::FrameTooLarge {
                    actual: total_seen,
                    limit: max_bytes,
                });
            }
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use magic_table_proto::{ClientToServerMessage, ServerToClientMessage};

    use super::*;

    #[test]
    fn sync_ndjson_roundtrips_and_rejects_oversized_frames_without_oom() {
        let limits = FrameLimits::new(128, 128);
        let mut wire = Vec::new();
        {
            let mut tx =
                StdioNdjsonTransport::new(Cursor::new(Vec::<u8>::new()), &mut wire, limits);
            tx.send_json(&ClientToServerMessage::Ping { nonce: 42 })
                .expect("send ping");
            assert_eq!(wire.last(), Some(&b'\n'));
        }
        {
            let mut rx = StdioNdjsonTransport::new(Cursor::new(&wire), Vec::<u8>::new(), limits);
            let msg: ClientToServerMessage = rx.recv_json().expect("recv ping");
            assert_eq!(msg, ClientToServerMessage::Ping { nonce: 42 });
            assert!(matches!(
                rx.recv_json::<ClientToServerMessage>(),
                Err(TransportError::Eof)
            ));
        }

        // Oversized inbound line (> 128 bytes) must be rejected and drained cleanly.
        let mut stream = Vec::new();
        stream.extend_from_slice(b"{\"type\":\"pong\",\"nonce\":1,\"pad\":\"");
        stream.extend_from_slice(&vec![b'a'; 500]);
        stream.extend_from_slice(b"\"}\n");
        stream.extend_from_slice(b"{\"type\":\"pong\",\"nonce\":99}\n");

        let mut rx = StdioNdjsonTransport::new(Cursor::new(stream), Vec::<u8>::new(), limits);
        let err = rx
            .recv_json::<ServerToClientMessage>()
            .expect_err("oversized line must fail");
        assert!(matches!(
            err,
            TransportError::FrameTooLarge { limit: 128, .. }
        ));
        // Subsequent valid line is still readable after draining the oversized frame.
        let next: ServerToClientMessage = rx.recv_json().expect("next frame readable");
        assert_eq!(next, ServerToClientMessage::Pong { nonce: 99 });
    }

    #[test]
    fn sync_ndjson_rejects_oversized_outbound_frame() {
        let limits = FrameLimits::new(1024, 16);
        let mut tx = StdioNdjsonTransport::new(Cursor::new(Vec::<u8>::new()), Vec::new(), limits);
        let err = tx
            .send_json(&ClientToServerMessage::Ping { nonce: 123_456 })
            .expect_err("outbound cap must trigger");
        assert!(matches!(
            err,
            TransportError::FrameTooLarge { limit: 16, .. }
        ));
    }

    #[tokio::test]
    async fn async_ndjson_roundtrips_and_enforces_frame_limit() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (c_read, c_write) = tokio::io::split(client_io);
        let (s_read, s_write) = tokio::io::split(server_io);

        let mut client = AsyncNdjsonTransport::new(
            tokio::io::BufReader::new(c_read),
            c_write,
            FrameLimits::new(1024, 1024),
        );
        let mut server = AsyncNdjsonTransport::new(
            tokio::io::BufReader::new(s_read),
            s_write,
            FrameLimits::new(64, 1024),
        );

        client
            .send_json(&ClientToServerMessage::Ping { nonce: 7 })
            .await
            .expect("send ping");
        let got: ClientToServerMessage = server.recv_json().await.expect("recv ping");
        assert_eq!(got, ClientToServerMessage::Ping { nonce: 7 });

        // Send a message > 64 bytes from client; server's 64-byte read cap rejects it.
        client
            .send_json(&ClientToServerMessage::RequestResync {
                game_id: "g".repeat(120),
            })
            .await
            .expect("client send under 1024");
        let err = server
            .recv_json::<ClientToServerMessage>()
            .await
            .expect_err("server must reject oversized frame");
        assert!(matches!(
            err,
            TransportError::FrameTooLarge { limit: 64, .. }
        ));
    }
}
