#![forbid(clippy::wildcard_enum_match_arm)]

//! Plain-text decklist parsing, canonical resolution, and format validation.

use std::collections::BTreeMap;

use magic_table_proto::{CardRef, DeckCardEntry, DeckSpec};
use serde::{Deserialize, Serialize};

use crate::catalog::CardCatalog;
use crate::error::CatalogError;
use crate::normalize::{canonical_lookup_key, normalize_card_name};

/// Logical decklist section header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecklistSection {
    /// Main deck library.
    Main,
    /// Sideboard / outside-game cards.
    Sideboard,
    /// Commander(s) starting in the Command zone.
    Commander,
    /// Declared companion.
    Companion,
}

/// One parsed line item from a plain-text decklist.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecklistLine {
    /// Copy count (`>= 1`).
    pub count: u32,
    /// Normalized card or face name.
    pub name: String,
}

/// Parsed plain-text decklist prior to catalog resolution.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decklist {
    /// Main-deck entries.
    pub main: Vec<DecklistLine>,
    /// Sideboard entries.
    pub sideboard: Vec<DecklistLine>,
    /// Command-zone commander entries.
    pub commanders: Vec<DecklistLine>,
    /// Optional declared companion card name.
    pub companion: Option<String>,
}

impl Decklist {
    /// Total number of cards in the main deck.
    #[must_use]
    pub fn main_count(&self) -> u32 {
        self.main.iter().map(|line| line.count).sum()
    }

    /// Total number of cards in the sideboard.
    #[must_use]
    pub fn sideboard_count(&self) -> u32 {
        self.sideboard.iter().map(|line| line.count).sum()
    }

    /// Resolves every card in the decklist strictly against `catalog`.
    ///
    /// # Errors
    /// Returns [`CatalogError::UnknownCards`] if any card name cannot be found.
    pub fn resolve(&self, catalog: &CardCatalog) -> Result<DeckSpec, CatalogError> {
        let (spec, unknown) = self.resolve_lenient(catalog);
        if !unknown.is_empty() {
            return Err(CatalogError::UnknownCards { cards: unknown });
        }
        Ok(spec)
    }

    /// Resolves every card against `catalog`, falling back to
    /// [`CardRef::normal`] for unrecognized names and returning the list of
    /// unknown card names alongside the constructed [`DeckSpec`].
    #[must_use]
    pub fn resolve_lenient(&self, catalog: &CardCatalog) -> (DeckSpec, Vec<String>) {
        let mut unknown = Vec::new();
        let mut resolve_one = |name: &str| -> CardRef {
            if let Some(card) = catalog.resolve_card_ref(name) {
                card
            } else {
                let normalized = normalize_card_name(name);
                if !unknown.contains(&normalized) {
                    unknown.push(normalized.clone());
                }
                CardRef::normal(normalized, None)
            }
        };

        let main = self
            .main
            .iter()
            .map(|line| DeckCardEntry {
                card: resolve_one(&line.name),
                count: line.count,
            })
            .collect();
        let sideboard = self
            .sideboard
            .iter()
            .map(|line| DeckCardEntry {
                card: resolve_one(&line.name),
                count: line.count,
            })
            .collect();
        let mut commanders = Vec::new();
        for line in &self.commanders {
            let card = resolve_one(&line.name);
            for _ in 0..line.count {
                commanders.push(card.clone());
            }
        }
        let companion = self.companion.as_deref().map(resolve_one);

        (
            DeckSpec {
                main,
                sideboard,
                commanders,
                companion,
            },
            unknown,
        )
    }
}

/// Parses a plain-text decklist supporting standard tournament export formats:
/// - Section headers (`Deck`, `Main`, `Mainboard`, `Sideboard`, `Commander`, `Companion`)
/// - `SB:` sideboard line prefixes
/// - Leading `//` or `#` comments (without disturbing split-card `" // "` names)
/// - `4 Lightning Bolt`, `4x Lightning Bolt`, and optional trailing set tags `(LEA) 161` / `[M11]`
///
/// Duplicate entries within the same section are merged while preserving first-seen order.
///
/// # Errors
/// Returns [`CatalogError::DecklistParse`] if a non-empty, non-comment line
/// cannot be parsed or specifies a zero quantity.
pub fn parse_decklist(input: &str) -> Result<Decklist, CatalogError> {
    let mut section = DecklistSection::Main;
    let mut deck = Decklist::default();
    let mut saw_main_card = false;
    let mut blank_line_after_main = false;

    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if saw_main_card && section == DecklistSection::Main {
                blank_line_after_main = true;
            }
            continue;
        }
        if trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }

        if let Some(header_section) = parse_section_header(trimmed) {
            section = header_section;
            blank_line_after_main = false;
            continue;
        }

        let (effective_section, body) = if let Some(rest) = trimmed
            .strip_prefix("SB:")
            .or_else(|| trimmed.strip_prefix("sb:"))
        {
            (DecklistSection::Sideboard, rest.trim())
        } else if blank_line_after_main && section == DecklistSection::Main {
            // Standard blank-line separator between main deck and sideboard.
            section = DecklistSection::Sideboard;
            blank_line_after_main = false;
            (section, trimmed)
        } else {
            (section, trimmed)
        };

        let (count, raw_name) = parse_quantity_and_name(body, line_no)?;
        let stripped_name = strip_trailing_set_suffix(raw_name);
        let name = normalize_card_name(stripped_name);
        if name.is_empty() {
            return Err(CatalogError::DecklistParse {
                line: line_no,
                detail: "card name must not be empty".to_owned(),
            });
        }

        match effective_section {
            DecklistSection::Main => {
                saw_main_card = true;
                push_merged(&mut deck.main, count, name);
            }
            DecklistSection::Sideboard => {
                push_merged(&mut deck.sideboard, count, name);
            }
            DecklistSection::Commander => {
                push_merged(&mut deck.commanders, count, name);
            }
            DecklistSection::Companion => {
                if count != 1 {
                    return Err(CatalogError::DecklistParse {
                        line: line_no,
                        detail: "companion quantity must be 1".to_owned(),
                    });
                }
                deck.companion = Some(name);
            }
        }
    }

    Ok(deck)
}

fn parse_section_header(line: &str) -> Option<DecklistSection> {
    let lower = line.trim_end_matches(':').trim().to_ascii_lowercase();
    match lower.as_str() {
        "deck" | "main" | "mainboard" | "main deck" => Some(DecklistSection::Main),
        "sideboard" | "side" => Some(DecklistSection::Sideboard),
        "commander" | "commanders" | "command" => Some(DecklistSection::Commander),
        "companion" => Some(DecklistSection::Companion),
        _ => None,
    }
}

fn parse_quantity_and_name(body: &str, line: usize) -> Result<(u32, &str), CatalogError> {
    let mut parts = body.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let rest = parts.next().map_or("", str::trim);
    let qty_token = first.strip_suffix(['x', 'X']).unwrap_or(first);
    let count: u32 = qty_token.parse().map_err(|_| CatalogError::DecklistParse {
        line,
        detail: format!("expected leading card quantity, found '{first}'"),
    })?;
    if count == 0 {
        return Err(CatalogError::DecklistParse {
            line,
            detail: "card quantity must be at least 1".to_owned(),
        });
    }
    if rest.is_empty() {
        return Err(CatalogError::DecklistParse {
            line,
            detail: "missing card name after quantity".to_owned(),
        });
    }
    Ok((count, rest))
}

fn strip_trailing_set_suffix(name: &str) -> &str {
    let trimmed = name.trim();
    // Strip trailing ` (SET) 123` or ` (SET)` or ` [SET]`.
    if let Some(open_paren) = trimmed.rfind(" (") {
        let tail = &trimmed[open_paren + 2..];
        if let Some(close_paren) = tail.find(')') {
            let set_code = &tail[..close_paren];
            let after_close = tail[close_paren + 1..].trim();
            let valid_set = (2..=6).contains(&set_code.len())
                && set_code
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
            let valid_collector = after_close.is_empty()
                || after_close
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '★');
            if valid_set && valid_collector {
                return trimmed[..open_paren].trim();
            }
        }
    }
    if let Some(open_bracket) = trimmed.rfind(" [")
        && trimmed.ends_with(']')
    {
        let set_code = &trimmed[open_bracket + 2..trimmed.len() - 1];
        if (2..=6).contains(&set_code.len())
            && set_code.chars().all(|ch| ch.is_ascii_alphanumeric())
        {
            return trimmed[..open_bracket].trim();
        }
    }
    trimmed
}

fn push_merged(entries: &mut Vec<DecklistLine>, count: u32, name: String) {
    let key = canonical_lookup_key(&name);
    if let Some(existing) = entries
        .iter_mut()
        .find(|line| canonical_lookup_key(&line.name) == key)
    {
        existing.count = existing.count.saturating_add(count);
    } else {
        entries.push(DecklistLine { count, name });
    }
}

/// Returns `true` if `name` is a standard or snow basic land exempt from
/// copy-count limits.
#[must_use]
pub fn is_basic_land_name(name: &str) -> bool {
    matches!(
        canonical_lookup_key(name).as_str(),
        "plains"
            | "island"
            | "swamp"
            | "mountain"
            | "forest"
            | "wastes"
            | "snow-covered plains"
            | "snow-covered island"
            | "snow-covered swamp"
            | "snow-covered mountain"
            | "snow-covered forest"
            | "snow-covered wastes"
    )
}

/// Format-level deck construction validation rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeckValidationRules {
    /// Minimum main-deck card count (excluding commanders unless exact total applies).
    pub min_main_cards: u32,
    /// Optional maximum main-deck card count.
    pub max_main_cards: Option<u32>,
    /// Maximum sideboard card count (`None` = unlimited).
    pub max_sideboard_cards: Option<u32>,
    /// Maximum copies of any non-basic card across main + sideboard (`None` = unlimited).
    pub max_copies_per_card: Option<u32>,
    /// Required commander count range `(min, max)`.
    pub commander_count_range: (u32, u32),
}

impl DeckValidationRules {
    /// Standard 60-card Constructed rules (min 60 main, max 15 sideboard, 4-of limit).
    #[must_use]
    pub const fn constructed() -> Self {
        Self {
            min_main_cards: 60,
            max_main_cards: None,
            max_sideboard_cards: Some(15),
            max_copies_per_card: Some(4),
            commander_count_range: (0, 0),
        }
    }

    /// 100-card singleton Commander rules (1–2 commanders, 98–99 main totaling 100, 1-of limit).
    #[must_use]
    pub const fn commander() -> Self {
        Self {
            min_main_cards: 98,
            max_main_cards: Some(99),
            max_sideboard_cards: Some(0),
            max_copies_per_card: Some(1),
            commander_count_range: (1, 2),
        }
    }

    /// 40-card Limited rules (min 40 main, unlimited sideboard, no copy cap).
    #[must_use]
    pub const fn limited() -> Self {
        Self {
            min_main_cards: 40,
            max_main_cards: None,
            max_sideboard_cards: None,
            max_copies_per_card: None,
            commander_count_range: (0, 0),
        }
    }

    /// Freeform / test rules (min 1 card, no copy cap).
    #[must_use]
    pub const fn freeform() -> Self {
        Self {
            min_main_cards: 1,
            max_main_cards: None,
            max_sideboard_cards: None,
            max_copies_per_card: None,
            commander_count_range: (0, 2),
        }
    }
}

/// Specific structural or format rule violation detected by [`validate_deck_spec`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeckValidationIssue {
    /// Main deck has fewer cards than `min_main_cards`.
    MainDeckTooSmall {
        /// Actual count.
        actual: u32,
        /// Minimum required.
        min: u32,
    },
    /// Main deck exceeds `max_main_cards`.
    MainDeckTooLarge {
        /// Actual count.
        actual: u32,
        /// Maximum allowed.
        max: u32,
    },
    /// Sideboard exceeds `max_sideboard_cards`.
    SideboardTooLarge {
        /// Actual count.
        actual: u32,
        /// Maximum allowed.
        max: u32,
    },
    /// Commander count outside allowed range.
    InvalidCommanderCount {
        /// Actual commander count.
        actual: u32,
        /// Minimum required.
        min: u32,
        /// Maximum allowed.
        max: u32,
    },
    /// A deck entry had quantity `0`.
    ZeroCountEntry {
        /// Card name.
        card_name: String,
    },
    /// Card exceeds per-card copy cap.
    TooManyCopies {
        /// Card name.
        card_name: String,
        /// Total copies across deck.
        actual: u32,
        /// Maximum allowed.
        max: u32,
    },
    /// Card was not found in the provided [`CardCatalog`].
    UnknownCard {
        /// Card name.
        card_name: String,
    },
}

/// Result returned by [`validate_deck_spec`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeckValidationReport {
    /// Main-deck total card count.
    pub main_count: u32,
    /// Sideboard total card count.
    pub sideboard_count: u32,
    /// Commander count.
    pub commander_count: u32,
    /// Detected violations (empty means valid).
    pub issues: Vec<DeckValidationIssue>,
}

impl DeckValidationReport {
    /// Returns `true` iff no validation issues were found.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.issues.is_empty()
    }
}

/// Validates a [`DeckSpec`] against `rules` and optionally verifies every card
/// against `catalog`.
#[must_use]
pub fn validate_deck_spec(
    deck: &DeckSpec,
    rules: &DeckValidationRules,
    catalog: Option<&CardCatalog>,
) -> DeckValidationReport {
    let mut issues = Vec::new();
    let mut main_count: u32 = 0;
    let mut sideboard_count: u32 = 0;
    let mut copy_counts: BTreeMap<String, (String, u32, bool)> = BTreeMap::new();

    for entry in &deck.main {
        if entry.count == 0 {
            issues.push(DeckValidationIssue::ZeroCountEntry {
                card_name: entry.card.full_name.clone(),
            });
            continue;
        }
        main_count = main_count.saturating_add(entry.count);
        record_card_copies(
            &mut copy_counts,
            &entry.card,
            entry.count,
            catalog,
            &mut issues,
        );
    }

    for entry in &deck.sideboard {
        if entry.count == 0 {
            issues.push(DeckValidationIssue::ZeroCountEntry {
                card_name: entry.card.full_name.clone(),
            });
            continue;
        }
        sideboard_count = sideboard_count.saturating_add(entry.count);
        record_card_copies(
            &mut copy_counts,
            &entry.card,
            entry.count,
            catalog,
            &mut issues,
        );
    }

    for commander in &deck.commanders {
        record_card_copies(&mut copy_counts, commander, 1, catalog, &mut issues);
    }
    if let Some(companion) = &deck.companion {
        check_catalog_presence(companion, catalog, &mut issues);
    }

    let commander_count = u32::try_from(deck.commanders.len()).unwrap_or(u32::MAX);
    if main_count < rules.min_main_cards {
        issues.push(DeckValidationIssue::MainDeckTooSmall {
            actual: main_count,
            min: rules.min_main_cards,
        });
    }
    if let Some(max_main) = rules.max_main_cards
        && main_count > max_main
    {
        issues.push(DeckValidationIssue::MainDeckTooLarge {
            actual: main_count,
            max: max_main,
        });
    }
    if let Some(max_sb) = rules.max_sideboard_cards
        && sideboard_count > max_sb
    {
        issues.push(DeckValidationIssue::SideboardTooLarge {
            actual: sideboard_count,
            max: max_sb,
        });
    }
    let (min_cmdr, max_cmdr) = rules.commander_count_range;
    if commander_count < min_cmdr || commander_count > max_cmdr {
        issues.push(DeckValidationIssue::InvalidCommanderCount {
            actual: commander_count,
            min: min_cmdr,
            max: max_cmdr,
        });
    }

    if let Some(max_copies) = rules.max_copies_per_card {
        for (_key, (display_name, count, is_basic)) in copy_counts {
            if !is_basic && count > max_copies {
                issues.push(DeckValidationIssue::TooManyCopies {
                    card_name: display_name,
                    actual: count,
                    max: max_copies,
                });
            }
        }
    }

    DeckValidationReport {
        main_count,
        sideboard_count,
        commander_count,
        issues,
    }
}

fn record_card_copies(
    copy_counts: &mut BTreeMap<String, (String, u32, bool)>,
    card: &CardRef,
    count: u32,
    catalog: Option<&CardCatalog>,
    issues: &mut Vec<DeckValidationIssue>,
) {
    let is_basic_from_catalog = check_catalog_presence(card, catalog, issues);
    let is_basic = is_basic_from_catalog || is_basic_land_name(&card.full_name);
    let key = card.oracle_id.as_deref().map_or_else(
        || canonical_lookup_key(&card.full_name),
        str::to_ascii_lowercase,
    );

    let entry = copy_counts
        .entry(key)
        .or_insert_with(|| (card.full_name.clone(), 0, is_basic));
    entry.1 = entry.1.saturating_add(count);
    entry.2 = entry.2 || is_basic;
}

fn check_catalog_presence(
    card: &CardRef,
    catalog: Option<&CardCatalog>,
    issues: &mut Vec<DeckValidationIssue>,
) -> bool {
    let Some(cat) = catalog else {
        return false;
    };
    if let Some(oid) = card.oracle_id.as_deref()
        && let Some(found) = cat.lookup_by_oracle_id(oid)
    {
        return found.is_basic_land;
    }
    if let Some((found, _)) = cat
        .lookup_by_name(&card.full_name)
        .or_else(|| cat.lookup_by_name(&card.face_name))
    {
        return found.is_basic_land;
    }
    let already_reported = issues.iter().any(|issue| {
        matches!(
            issue,
            DeckValidationIssue::UnknownCard { card_name } if card_name == &card.full_name
        )
    });
    if !already_reported {
        issues.push(DeckValidationIssue::UnknownCard {
            card_name: card.full_name.clone(),
        });
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_decklist_with_sections_comments_and_set_codes() {
        let raw = r"
            // Mono-Red sample list
            Deck
            4x Lightning Bolt (LEA) 161
            4 Goblin Guide [ZEN]
            4 Bonecrusher Giant // Stomp
            2 Lightning Bolt
            20 Mountain

            Sideboard
            SB: 3 Wear / Tear
            2 Pithing Needle (RTR) 231
        ";
        let list = parse_decklist(raw).expect("parse decklist");
        assert_eq!(list.main_count(), 34);
        assert_eq!(list.sideboard_count(), 5);
        assert_eq!(list.main[0].name, "Lightning Bolt");
        assert_eq!(list.main[0].count, 6);
        assert_eq!(list.main[2].name, "Bonecrusher Giant // Stomp");
        assert_eq!(list.sideboard[0].name, "Wear // Tear");

        let catalog = CardCatalog::builtin();
        let spec = list.resolve(&catalog).expect("resolve against builtin");
        assert_eq!(spec.main.len(), 4);
        assert_eq!(spec.sideboard.len(), 2);

        let report = validate_deck_spec(&spec, &DeckValidationRules::constructed(), Some(&catalog));
        assert!(!report.is_valid());
        assert!(report.issues.iter().any(|issue| matches!(
            issue,
            DeckValidationIssue::TooManyCopies { card_name, actual: 6, max: 4 }
                if card_name == "Lightning Bolt"
        )));
        assert!(report.issues.iter().any(|issue| matches!(
            issue,
            DeckValidationIssue::MainDeckTooSmall {
                actual: 34,
                min: 60
            }
        )));
    }

    #[test]
    fn valid_constructed_deck_passes_validation() {
        let raw = r"
            4 Lightning Bolt
            4 Shock
            4 Goblin Guide
            4 Monastery Swiftspear
            4 Bonecrusher Giant // Stomp
            4 Mogg Fanatic
            4 Fire // Ice
            4 Opt
            4 Consider
            4 Ponder
            10 Mountain
            10 Island

            3 Wear // Tear
            2 Pithing Needle
        ";
        let list = parse_decklist(raw).expect("parse");
        let catalog = CardCatalog::builtin();
        let spec = list.resolve(&catalog).expect("resolve");
        let report = validate_deck_spec(&spec, &DeckValidationRules::constructed(), Some(&catalog));
        assert!(
            report.is_valid(),
            "expected valid deck, got {:?}",
            report.issues
        );
        assert_eq!(report.main_count, 60);
        assert_eq!(report.sideboard_count, 5);
    }
}
