#![forbid(clippy::wildcard_enum_match_arm)]

//! Error types for `magic-table-conformance`.

use magic_table_runner::RunnerError;
use thiserror::Error;

/// Errors returned while executing conformance gates.
#[derive(Debug, Error)]
pub enum ConformanceError {
    /// Host driver or runner failure.
    #[error("runner error: {0}")]
    Runner(#[from] RunnerError),

    /// JSON serialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Invalid gate configuration.
    #[error("invalid conformance config: {0}")]
    InvalidConfig(String),
}
