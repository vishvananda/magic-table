#![forbid(clippy::wildcard_enum_match_arm)]

//! Canonical card identity, layouts, cast methods, and deck disclosure types.

use serde::{Deserialize, Serialize};

/// Canonical structured card reference carrying both English face identity and
/// optional Scryfall Oracle UUID so name-only and UUID-keyed engines
/// interoperate cleanly without string-splitting heuristics.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CardRef {
    /// Canonical Scryfall full card name (NFC-normalized), e.g.
    /// `"Bonecrusher Giant // Stomp"` or `"Lightning Bolt"`.
    pub full_name: String,
    /// Canonical active face name, e.g. `"Stomp"`, `"Bonecrusher Giant"`, or
    /// `"Treasure"`.
    pub face_name: String,
    /// Face index (`0` = primary/front/left, `1` = back/adventure/omen/right,
    /// `2+` = specialized/room/other).
    pub face_index: u8,
    /// Explicit card/token layout.
    pub layout: CardLayout,
    /// Lowercase hyphenated Scryfall Oracle UUID (`None` only for custom test
    /// cards or pure non-card emblems).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oracle_id: Option<String>,
}

impl CardRef {
    /// Constructs a canonical single-face card reference.
    #[must_use]
    pub fn normal(name: impl Into<String>, oracle_id: Option<String>) -> Self {
        let name = name.into();
        Self {
            face_name: name.clone(),
            full_name: name,
            face_index: 0,
            layout: CardLayout::Normal,
            oracle_id,
        }
    }
}

/// Explicit physical/logical card layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardLayout {
    /// Standard single-face Magic card.
    Normal,
    /// Split card (e.g., `Fire // Ice`, Fuse).
    Split,
    /// Adventure card (e.g., `Bonecrusher Giant // Stomp`).
    Adventure,
    /// Omen card.
    Omen,
    /// Modal double-faced card.
    ModalDfc,
    /// Transforming double-faced card.
    TransformingDfc,
    /// Kamigawa flip card.
    Flip,
    /// Two-door Room enchantment.
    Room,
    /// Meld card or melded permanent.
    Meld,
    /// Aftermath split card.
    Aftermath,
    /// Prepared-face layout.
    Prepare,
    /// Standard non-copy token (e.g., `Treasure`, `1/1 Soldier`).
    Token,
    /// Token created as a copy of a printed card (e.g., Embalm, Offspring,
    /// Fable reflection); `oracle_id` identifies the copied card.
    TokenCopy,
    /// Command-zone emblem.
    Emblem,
}

/// Method by which a spell is cast or card is played.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CastMethodTag {
    /// Standard cast of the primary face.
    Normal,
    /// Casting or playing the back/modal face.
    BackFace,
    /// Casting the Adventure face.
    Adventure,
    /// Casting the Omen face.
    Omen,
    /// Casting both halves fused.
    Fuse,
    /// Casting via Flashback.
    Flashback,
    /// Casting via Escape.
    Escape,
    /// Casting a Foretold card from exile.
    Foretell,
    /// Casting a Plotted card from exile.
    Plot,
    /// Casting via Madness.
    Madness,
    /// Casting via Miracle.
    Miracle,
    /// Casting face-down (Morph / Megamorph / Disguise).
    FaceDown,
    /// Casting via Prototype.
    Prototype,
    /// Casting via Blitz / Dash / Evoke / Impending / similar alt cost.
    AlternativeCost,
    /// Casting without paying its mana cost.
    Free,
    /// Casting a spell copy or card copy (e.g., Isochron Scepter / Storm).
    Copy,
    /// Activating Ninjutsu / Commander Ninjutsu / Sneak.
    Ninjutsu,
}

/// One line item in a decklist.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckCardEntry {
    /// Card identity.
    pub card: CardRef,
    /// Number of copies.
    pub count: u32,
}

/// Complete deck specification for one seat.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeckSpec {
    /// Main library entries.
    pub main: Vec<DeckCardEntry>,
    /// Sideboard / outside-game entries.
    #[serde(default)]
    pub sideboard: Vec<DeckCardEntry>,
    /// Command-zone commanders (for Commander/Brawl formats).
    #[serde(default)]
    pub commanders: Vec<CardRef>,
    /// Declared companion, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion: Option<CardRef>,
}

/// Match-level decklist disclosure policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeckDisclosure {
    /// All seats receive exact opponent main/sideboard decklists at `game_start`.
    Open,
    /// Seats receive only opponent zone counts and public commanders at `game_start`.
    Closed,
}

/// What a seat is permitted to know about another seat's deck at `game_start`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "disclosure", rename_all = "snake_case")]
pub enum DisclosedDeck {
    /// Full exact decklist (`DeckDisclosure::Open`).
    Exact {
        /// Exact decklist.
        deck: DeckSpec,
    },
    /// Counts and public commanders only (`DeckDisclosure::Closed`).
    CountsOnly {
        /// Main-deck card count.
        main_count: u32,
        /// Sideboard card count.
        sideboard_count: u32,
        /// Public commanders in the Command zone (CR 903.3).
        #[serde(default)]
        commanders: Vec<CardRef>,
    },
}
