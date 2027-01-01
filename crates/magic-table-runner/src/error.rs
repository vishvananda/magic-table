#![forbid(clippy::wildcard_enum_match_arm)]

//! Error types for `magic-table-runner`.

use magic_table_botkit::BeliefError;
use magic_table_catalog::CatalogError;
use magic_table_proto::SeatId;
use magic_table_transport::TransportError;
use thiserror::Error;

/// Errors returned by `magic-table-runner`.
#[derive(Debug, Error)]
pub enum RunnerError {
    /// Transport framing or pipe I/O failure.
    #[error("transport error: {0}")]
    Transport(#[from] TransportError),

    /// Underlying filesystem or process I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON codec failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Card catalog or decklist parsing error.
    #[error("catalog error: {0}")]
    Catalog(#[from] CatalogError),

    /// Cursor hash-chain verification failure in archived match logs.
    #[error("archive cursor verification error: {0}")]
    ArchiveVerification(#[from] BeliefError),

    /// Protocol version or capability negotiation mismatch.
    #[error("capability mismatch: {0}")]
    CapabilityMismatch(String),

    /// Host or bot sent an unexpected wire message.
    #[error("unexpected protocol message: {0}")]
    UnexpectedMessage(String),

    /// Match configuration was invalid.
    #[error("invalid match configuration: {0}")]
    InvalidConfig(String),

    /// Subprocess failed to start or exited unexpectedly.
    #[error("subprocess error ({role}): {detail}")]
    Subprocess {
        /// Process role (`"host"`, `"bot[0]"`, etc.).
        role: String,
        /// Diagnostic detail.
        detail: String,
    },

    /// Safety step limit exceeded before game termination.
    #[error("match exceeded max_steps ({max_steps}) without terminating")]
    StepLimitExceeded {
        /// Configured step limit.
        max_steps: usize,
    },

    /// Missing seat projection bundle in host `StepResult`.
    #[error("host StepResult omitted projection for seat {seat:?}")]
    MissingSeatProjection {
        /// Missing seat.
        seat: SeatId,
    },
}
