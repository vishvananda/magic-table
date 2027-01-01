#![forbid(clippy::wildcard_enum_match_arm)]

//! Hard framing limits and socket tuning helpers (`design/spec.md` §2.1 & §4.3).

use std::collections::BTreeMap;
use std::time::Duration;

pub use magic_table_proto::{
    MAX_BOT_FRAME_BYTES, MAX_EXTENSIONS_BYTES, MAX_HOST_FRAME_BYTES, MAX_SETUP_FRAME_BYTES,
};

use crate::error::TransportError;

/// Normative maximum serialized byte size for an incremental `RedactedEvent`
/// batch (`design/spec.md` §2.1: 256 KiB).
pub const MAX_EVENT_BATCH_BYTES: usize = 256 * 1024;

/// Hard frame size limit for handshake messages (`hello`, `hello_ack`,
/// `join_table`, `resume_table`: 256 KiB).
pub const MAX_HANDSHAKE_FRAME_BYTES: usize = 256 * 1024;

/// Hard frame size limit for `Host -> Runner/Server` messages (`StepResult`
/// bundling up to 8 seats plus optional `public_view`: 16 MiB).
pub const MAX_HOST_TO_RUNNER_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Upper frame size ceiling for `Runner/Server -> Bot` transport envelopes
/// (4 MiB; per-message `choose` frames target [`MAX_HOST_FRAME_BYTES`] = 2 MiB).
pub const MAX_RUNNER_TO_BOT_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Default WebSocket keepalive `Ping` interval (`design/spec.md` §4.3: 15 s).
pub const DEFAULT_WS_PING_INTERVAL: Duration = Duration::from_secs(15);

/// Directional hard byte caps enforced before JSON parsing and before wire
/// writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameLimits {
    /// Maximum accepted inbound frame size in bytes (excluding NDJSON trailing `\n`).
    pub max_read_bytes: usize,
    /// Maximum permitted outbound frame size in bytes (excluding NDJSON trailing `\n`).
    pub max_write_bytes: usize,
}

impl FrameLimits {
    /// Constructs custom directional frame limits.
    #[must_use]
    pub const fn new(max_read_bytes: usize, max_write_bytes: usize) -> Self {
        Self {
            max_read_bytes,
            max_write_bytes,
        }
    }

    /// Limits for `table-runner` / `table-server` communicating with a Host engine
    /// (reads up to 16 MiB `StepResult`, writes up to 512 KiB `NewGame` / `ValidateDeck`).
    #[must_use]
    pub const fn runner_to_host() -> Self {
        Self {
            max_read_bytes: MAX_HOST_TO_RUNNER_FRAME_BYTES,
            max_write_bytes: MAX_SETUP_FRAME_BYTES,
        }
    }

    /// Limits for a Host engine communicating with `table-runner` / `table-server`.
    #[must_use]
    pub const fn host_to_runner() -> Self {
        Self {
            max_read_bytes: MAX_SETUP_FRAME_BYTES,
            max_write_bytes: MAX_HOST_TO_RUNNER_FRAME_BYTES,
        }
    }

    /// Limits for `table-runner` / `table-server` communicating with a Bot or
    /// spectator client (`design/spec.md` §2.1: reads up to 64 KiB, writes up to 2 MiB).
    #[must_use]
    pub const fn server_to_bot() -> Self {
        Self {
            max_read_bytes: MAX_BOT_FRAME_BYTES,
            max_write_bytes: MAX_HOST_FRAME_BYTES,
        }
    }

    /// Limits for a Bot client communicating with `table-runner` / `table-server`
    /// (`design/spec.md` §2.1: reads up to 2 MiB, writes up to 64 KiB).
    #[must_use]
    pub const fn bot_to_server() -> Self {
        Self {
            max_read_bytes: MAX_HOST_FRAME_BYTES,
            max_write_bytes: MAX_BOT_FRAME_BYTES,
        }
    }

    /// Limits for an initial handshake exchange (256 KiB bidirectional).
    #[must_use]
    pub const fn handshake() -> Self {
        Self {
            max_read_bytes: MAX_HANDSHAKE_FRAME_BYTES,
            max_write_bytes: MAX_HANDSHAKE_FRAME_BYTES,
        }
    }
}

/// Validates that an `extensions` map fits within [`MAX_EXTENSIONS_BYTES`].
///
/// # Errors
/// Returns [`TransportError::ExtensionsTooLarge`] if serialized extensions
/// exceed 16 KiB, or [`TransportError::Json`] on serialization error.
pub fn validate_extensions_budget(
    extensions: &BTreeMap<String, serde_json::Value>,
) -> Result<(), TransportError> {
    if extensions.is_empty() {
        return Ok(());
    }
    let size = serde_json::to_vec(extensions)?.len();
    if size > MAX_EXTENSIONS_BYTES {
        return Err(TransportError::ExtensionsTooLarge {
            actual: size,
            limit: MAX_EXTENSIONS_BYTES,
        });
    }
    Ok(())
}

/// Enables `TCP_NODELAY` on an async Tokio TCP socket (`design/spec.md` §1.1 & §4.3).
///
/// # Errors
/// Returns [`TransportError::Io`] if the socket option fails.
pub fn configure_tcp_nodelay(stream: &tokio::net::TcpStream) -> Result<(), TransportError> {
    stream.set_nodelay(true)?;
    Ok(())
}

/// Enables `TCP_NODELAY` on a standard library TCP socket.
///
/// # Errors
/// Returns [`TransportError::Io`] if the socket option fails.
pub fn configure_std_tcp_nodelay(stream: &std::net::TcpStream) -> Result<(), TransportError> {
    stream.set_nodelay(true)?;
    Ok(())
}
