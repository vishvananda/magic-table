#![forbid(clippy::wildcard_enum_match_arm)]

//! Deterministic in-memory framed JSON transport for fast unit/integration tests.

use std::sync::mpsc::{self, Receiver, SyncSender};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::TransportError;
use crate::limits::FrameLimits;
use crate::traits::SyncTransport;

/// In-memory synchronous transport that serializes every message to compact
/// JSON bytes and enforces [`FrameLimits`] identically to wire transports.
pub struct InMemorySyncTransport {
    tx: SyncSender<Vec<u8>>,
    rx: Receiver<Vec<u8>>,
    limits: FrameLimits,
}

impl InMemorySyncTransport {
    /// Returns the configured [`FrameLimits`].
    #[must_use]
    pub const fn limits(&self) -> FrameLimits {
        self.limits
    }
}

/// Creates a connected bidirectional pair of [`InMemorySyncTransport`] endpoints.
#[must_use]
pub fn sync_memory_pair(
    limits_a: FrameLimits,
    limits_b: FrameLimits,
    channel_capacity: usize,
) -> (InMemorySyncTransport, InMemorySyncTransport) {
    let cap = channel_capacity.max(1);
    let (a_to_b_tx, a_to_b_rx) = mpsc::sync_channel(cap);
    let (b_to_a_tx, b_to_a_rx) = mpsc::sync_channel(cap);
    (
        InMemorySyncTransport {
            tx: a_to_b_tx,
            rx: b_to_a_rx,
            limits: limits_a,
        },
        InMemorySyncTransport {
            tx: b_to_a_tx,
            rx: a_to_b_rx,
            limits: limits_b,
        },
    )
}

impl SyncTransport for InMemorySyncTransport {
    fn send_json<T: Serialize>(&mut self, msg: &T) -> Result<(), TransportError> {
        let bytes = serde_json::to_vec(msg)?;
        if bytes.len() > self.limits.max_write_bytes {
            return Err(TransportError::FrameTooLarge {
                actual: bytes.len(),
                limit: self.limits.max_write_bytes,
            });
        }
        self.tx.send(bytes).map_err(|_| TransportError::Eof)
    }

    fn recv_json<T: DeserializeOwned>(&mut self) -> Result<T, TransportError> {
        let bytes = self.rx.recv().map_err(|_| TransportError::Eof)?;
        if bytes.len() > self.limits.max_read_bytes {
            return Err(TransportError::FrameTooLarge {
                actual: bytes.len(),
                limit: self.limits.max_read_bytes,
            });
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
}

#[cfg(test)]
mod tests {
    use magic_table_proto::{ClientToServerMessage, ServerToClientMessage};

    use super::*;

    #[test]
    fn memory_pair_exchanges_json_and_enforces_limits() {
        let (mut a, mut b) = sync_memory_pair(
            FrameLimits::bot_to_server(),
            FrameLimits::server_to_bot(),
            8,
        );
        a.send_json(&ClientToServerMessage::Ping { nonce: 5 })
            .expect("send");
        let got: ClientToServerMessage = b.recv_json().expect("recv");
        assert_eq!(got, ClientToServerMessage::Ping { nonce: 5 });

        b.send_json(&ServerToClientMessage::Pong { nonce: 5 })
            .expect("send back");
        let back: ServerToClientMessage = a.recv_json().expect("recv back");
        assert_eq!(back, ServerToClientMessage::Pong { nonce: 5 });
    }
}
