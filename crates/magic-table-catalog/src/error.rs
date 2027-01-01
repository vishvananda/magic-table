#![forbid(clippy::wildcard_enum_match_arm)]

//! Error types for `magic-table-catalog`.

use thiserror::Error;

/// Errors returned while loading card catalogs, parsing decklists, or
/// resolving card references.
#[derive(Debug, Error)]
pub enum CatalogError {
    /// Failed to parse JSON catalog data.
    #[error("invalid catalog JSON: {0}")]
    Json(#[from] serde_json::Error),

    /// A card entry in the catalog was structurally invalid.
    #[error("invalid catalog entry for '{name}': {reason}")]
    InvalidEntry {
        /// Card name.
        name: String,
        /// Reason the entry is invalid.
        reason: String,
    },

    /// Failed to parse a plain-text decklist line.
    #[error("decklist parse error at line {line}: {detail}")]
    DecklistParse {
        /// One-based line number.
        line: usize,
        /// Diagnostic detail.
        detail: String,
    },

    /// One or more card names in a decklist could not be resolved in the catalog.
    #[error("unknown cards in decklist: {cards:?}")]
    UnknownCards {
        /// Unresolved card names.
        cards: Vec<String>,
    },
}
