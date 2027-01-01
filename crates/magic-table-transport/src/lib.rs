#![forbid(clippy::wildcard_enum_match_arm)]

//! Dual-transport framing layer for `magic-table/v1` (`design/spec.md` §2).
//!
//! Provides identical JSON message framing over:
//! - Local stdio / pipe NDJSON (`StdioNdjsonTransport` and `AsyncNdjsonTransport`)
//!   with OOM-safe bounded line reading.
//! - Remote RFC 6455 WebSocket JSON text frames (`WebSocketTransport`) with
//!   `TCP_NODELAY`, binary-frame refusal, frame-size enforcement, and Ping/Pong
//!   keepalive handling.
//! - Deterministic in-memory transports (`InMemorySyncTransport`) for tests.

pub mod error;
pub mod limits;
pub mod memory;
pub mod ndjson;
pub mod traits;
pub mod websocket;

pub use error::TransportError;
pub use limits::{
    DEFAULT_WS_PING_INTERVAL, FrameLimits, MAX_BOT_FRAME_BYTES, MAX_EVENT_BATCH_BYTES,
    MAX_EXTENSIONS_BYTES, MAX_HANDSHAKE_FRAME_BYTES, MAX_HOST_FRAME_BYTES,
    MAX_HOST_TO_RUNNER_FRAME_BYTES, MAX_RUNNER_TO_BOT_FRAME_BYTES, MAX_SETUP_FRAME_BYTES,
    configure_std_tcp_nodelay, configure_tcp_nodelay, validate_extensions_budget,
};
pub use memory::{InMemorySyncTransport, sync_memory_pair};
pub use ndjson::{AsyncNdjsonTransport, StdioNdjsonTransport};
pub use traits::{AsyncTransport, SyncTransport};
pub use websocket::{WebSocketConfig, WebSocketTransport};
