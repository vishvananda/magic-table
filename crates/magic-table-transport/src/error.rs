#![forbid(clippy::wildcard_enum_match_arm)]

//! Transport error types for `magic-table-transport`.

use thiserror::Error;

/// Errors returned by `magic-table-transport` readers and writers.
#[derive(Debug, Error)]
pub enum TransportError {
    /// Underlying OS I/O error.
    #[error("transport I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization failed.
    #[error("JSON codec error: {0}")]
    Json(#[from] serde_json::Error),

    /// Frame exceeded the configured byte ceiling before or during framing.
    #[error("frame too large: {actual} bytes exceeds limit of {limit} bytes")]
    FrameTooLarge {
        /// Observed or attempted byte length (at least `limit + 1`).
        actual: usize,
        /// Configured hard byte limit.
        limit: usize,
    },

    /// A message's `extensions` map exceeded [`crate::MAX_EXTENSIONS_BYTES`].
    #[error("extensions payload too large: {actual} bytes exceeds limit of {limit} bytes")]
    ExtensionsTooLarge {
        /// Serialized extension map byte size.
        actual: usize,
        /// Configured limit.
        limit: usize,
    },

    /// Peer sent an unsupported WebSocket frame opcode (e.g., binary frame).
    #[error("unsupported frame type: {kind}")]
    UnsupportedFrameType {
        /// Frame type name.
        kind: &'static str,
    },

    /// Frame was not valid UTF-8.
    #[error("invalid UTF-8 frame: {0}")]
    InvalidUtf8(#[from] std::string::FromUtf8Error),

    /// Wire framing invariant violation (e.g., embedded newline or invalid URL).
    #[error("invalid frame: {0}")]
    InvalidFrame(String),

    /// WebSocket protocol or handshake failure.
    #[error("WebSocket error: {0}")]
    WebSocket(String),

    /// Clean EOF or graceful peer disconnect.
    #[error("transport closed (EOF)")]
    Eof,
}
