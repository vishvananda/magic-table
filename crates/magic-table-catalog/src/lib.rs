#![forbid(clippy::wildcard_enum_match_arm)]

//! Canonical card identity lookup, NFC/diacritic name normalization, split/DFC
//! face parsing, plain-text decklist parsing, and deck validation for
//! `magic-table/v1`.

pub mod catalog;
pub mod decklist;
pub mod error;
pub mod normalize;

pub use catalog::{CardCatalog, CardEntry, CardFaceEntry};
pub use decklist::{
    DeckValidationIssue, DeckValidationReport, DeckValidationRules, Decklist, DecklistLine,
    DecklistSection, is_basic_land_name, parse_decklist, validate_deck_spec,
};
pub use error::CatalogError;
pub use normalize::{
    canonical_lookup_key, normalize_card_name, normalize_oracle_id, parse_face_names,
};
