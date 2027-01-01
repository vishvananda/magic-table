#![forbid(clippy::wildcard_enum_match_arm)]

//! Shared synchronous and asynchronous JSON transport traits.

use std::future::Future;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::TransportError;

/// Blocking framed JSON message transport (local stdio pipes, in-memory tests).
pub trait SyncTransport {
    /// Serializes and sends one compact JSON frame.
    ///
    /// # Errors
    /// Returns [`TransportError`] if encoding, frame-size bounds, or I/O fails.
    fn send_json<T: Serialize>(&mut self, msg: &T) -> Result<(), TransportError>;

    /// Reads and deserializes one compact JSON frame.
    ///
    /// # Errors
    /// Returns [`TransportError::Eof`] on clean disconnect,
    /// [`TransportError::FrameTooLarge`] if the peer exceeded the configured
    /// frame cap, or another [`TransportError`] on framing/decode/I/O errors.
    fn recv_json<T: DeserializeOwned>(&mut self) -> Result<T, TransportError>;
}

/// Non-blocking framed JSON message transport (async stdio, RFC 6455 WebSocket).
pub trait AsyncTransport {
    /// Serializes and sends one compact JSON frame.
    fn send_json<T: Serialize + Sync>(
        &mut self,
        msg: &T,
    ) -> impl Future<Output = Result<(), TransportError>> + Send;

    /// Reads and deserializes one compact JSON frame.
    fn recv_json<T: DeserializeOwned>(
        &mut self,
    ) -> impl Future<Output = Result<T, TransportError>> + Send;
}
