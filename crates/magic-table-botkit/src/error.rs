#![forbid(clippy::wildcard_enum_match_arm)]

//! Error types for `magic-table-botkit`.

use magic_table_proto::RejectionReasonCode;
use magic_table_transport::TransportError;
use thiserror::Error;

use crate::belief::BeliefError;

/// Top-level error type returned by `magic-table-botkit` components.
#[derive(Debug, Error)]
pub enum BotkitError {
    /// Underlying transport error.
    #[error("transport error: {0}")]
    Transport(#[from] TransportError),

    /// Stream cursor or belief-tracking invariant violation.
    #[error("belief error: {0}")]
    Belief(#[from] BeliefError),

    /// Server reported a protocol-level error.
    #[error("protocol error ({reason_code:?}): {detail}")]
    ProtocolError {
        /// Machine rejection code.
        reason_code: RejectionReasonCode,
        /// Diagnostic text.
        detail: String,
    },

    /// Unexpected wire message sequence during handshake or match play.
    #[error("unexpected protocol message: {0}")]
    UnexpectedMessage(String),

    /// Invalid combat selection produced during local factorization.
    #[error("invalid combat selection: {0}")]
    InvalidCombatSelection(String),

    /// Attempted to resume a remote table without a prior `StreamCursor`.
    #[error("cannot resume table without a recorded stream cursor")]
    MissingResumeCursor,
}
