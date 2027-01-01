#![forbid(clippy::wildcard_enum_match_arm)]

//! Error types for `magic-table-server`.

use magic_table_runner::RunnerError;
use thiserror::Error;

/// Errors returned by `magic-table-server`.
#[derive(Debug, Error)]
pub enum ServerError {
    /// Socket bind or I/O failure.
    #[error("server I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Host driver or runner failure.
    #[error("host error: {0}")]
    Runner(#[from] RunnerError),

    /// Background host task panicked or was canceled.
    #[error("blocking host task failed: {0}")]
    TaskJoin(String),

    /// Invalid configuration or HTTP request.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
}
