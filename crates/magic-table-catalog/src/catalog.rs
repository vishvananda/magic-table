#![forbid(clippy::wildcard_enum_match_arm)]

//! Canonical card catalog and `CardRef` resolution (`design/protocol.md` §1.3).

use std::collections::{BTreeSet, HashMap};

use magic_table_proto::{CardLayout, CardRef};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::CatalogError;
use crate::normalize::{
    canonical_lookup_key, normalize_card_name, normalize_oracle_id, parse_face_names,
};

/// Metadata for a single printed face of a catalog card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardFaceEntry {
    /// Canonical NFC face name.
    pub face_name: String,
    /// Zero-based face index (`0` = front/left, `1` = back/adventure/right).
    pub face_index: u8,
    /// Printed mana cost string (e.g., `"{1}{R}"`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mana_cost: Option<String>,
    /// Face mana value.
    #[serde(default)]
    pub mana_value: u32,
    /// Printed type line.
    #[serde(default)]
    pub type_line: String,
    /// Printed colors (`"W"`, `"U"`, `"B"`, `"R"`, `"G"`).
    #[serde(default)]
    pub colors: Vec<String>,
    /// Printed power string (may be `"*"` or numeric), if creature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power: Option<String>,
    /// Printed toughness string, if creature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toughness: Option<String>,
}

/// Canonical entry in a [`CardCatalog`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardEntry {
    /// Lowercase hyphenated Scryfall Oracle UUID.
    pub oracle_id: String,
    /// Canonical full card name (NFC, joined with `" // "` for multi-face cards).
    pub full_name: String,
    /// Explicit physical/logical card layout.
    pub layout: CardLayout,
    /// Printed faces ordered by `face_index`.
    pub faces: Vec<CardFaceEntry>,
    /// Whether this card is exempt from the four-copy / singleton deck cap as a basic land.
    #[serde(default)]
    pub is_basic_land: bool,
}

impl CardEntry {
    /// Builds a [`CardRef`] referencing the requested `face_index` (falling
    /// back to face `0` if out of bounds).
    #[must_use]
    pub fn card_ref(&self, face_index: u8) -> CardRef {
        let face = self
            .faces
            .iter()
            .find(|face| face.face_index == face_index)
            .or_else(|| self.faces.first());
        let (face_name, resolved_index) = match face {
            Some(found) => (found.face_name.clone(), found.face_index),
            None => (self.full_name.clone(), 0),
        };
        CardRef {
            full_name: self.full_name.clone(),
            face_name,
            face_index: resolved_index,
            layout: self.layout,
            oracle_id: Some(self.oracle_id.clone()),
        }
    }
}

/// Indexed canonical card catalog supporting O(1) lookup by Oracle UUID,
/// normalized full card name, or individual face name.
#[derive(Clone, Debug, Default)]
pub struct CardCatalog {
    entries: Vec<CardEntry>,
    by_oracle_id: HashMap<String, usize>,
    by_full_key: HashMap<String, usize>,
    by_face_key: HashMap<String, Vec<(usize, u8)>>,
}

impl CardCatalog {
    /// Creates an empty catalog.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Creates a catalog pre-populated with a curated clean-room set of staple
    /// single-face, split, adventure, modal DFC, transforming DFC, aftermath,
    /// flip, meld, and token cards for testing and Phase 0 bootstrapping.
    #[must_use]
    pub fn builtin() -> Self {
        let mut catalog = Self::empty();
        for entry in builtin_entries() {
            let _ = catalog.insert(entry);
        }
        catalog
    }

    /// Loads entries from a JSON string representing either a compact
    /// `Vec<CardEntry>` or a Scryfall-style Oracle Cards JSON array.
    ///
    /// # Errors
    /// Returns [`CatalogError::Json`] if JSON decoding fails or
    /// [`CatalogError::InvalidEntry`] if an entry has an empty name or missing faces.
    pub fn from_json_str(json: &str) -> Result<Self, CatalogError> {
        if let Ok(entries) = serde_json::from_str::<Vec<CardEntry>>(json) {
            let mut catalog = Self::empty();
            for entry in entries {
                catalog.insert(entry)?;
            }
            return Ok(catalog);
        }

        let scryfall_records: Vec<ScryfallOracleRecord> = serde_json::from_str(json)?;
        let mut catalog = Self::empty();
        for record in scryfall_records {
            catalog.insert(record.into_entry()?)?;
        }
        Ok(catalog)
    }

    /// Inserts or replaces an entry in the catalog.
    ///
    /// # Errors
    /// Returns [`CatalogError::InvalidEntry`] if `full_name` or `oracle_id` is empty.
    pub fn insert(&mut self, mut entry: CardEntry) -> Result<(), CatalogError> {
        entry.full_name = normalize_card_name(&entry.full_name);
        entry.oracle_id = normalize_oracle_id(&entry.oracle_id);
        if entry.full_name.is_empty() {
            return Err(CatalogError::InvalidEntry {
                name: entry.full_name,
                reason: "full_name must not be empty".to_owned(),
            });
        }
        if entry.oracle_id.is_empty() {
            return Err(CatalogError::InvalidEntry {
                name: entry.full_name,
                reason: "oracle_id must not be empty".to_owned(),
            });
        }
        if entry.faces.is_empty() {
            let face_names = parse_face_names(&entry.full_name);
            for (idx, face_name) in face_names.into_iter().enumerate() {
                let face_index = u8::try_from(idx).unwrap_or(u8::MAX);
                entry.faces.push(CardFaceEntry {
                    face_name,
                    face_index,
                    mana_cost: None,
                    mana_value: 0,
                    type_line: String::new(),
                    colors: Vec::new(),
                    power: None,
                    toughness: None,
                });
            }
        } else {
            for face in &mut entry.faces {
                face.face_name = normalize_card_name(&face.face_name);
            }
        }

        let idx = if let Some(&existing_idx) = self.by_oracle_id.get(&entry.oracle_id) {
            self.entries[existing_idx] = entry;
            existing_idx
        } else {
            let new_idx = self.entries.len();
            self.entries.push(entry);
            new_idx
        };

        let stored = &self.entries[idx];
        self.by_oracle_id.insert(stored.oracle_id.clone(), idx);
        self.by_full_key
            .insert(canonical_lookup_key(&stored.full_name), idx);

        for face in &stored.faces {
            let key = canonical_lookup_key(&face.face_name);
            let list = self.by_face_key.entry(key).or_default();
            if !list.contains(&(idx, face.face_index)) {
                list.push((idx, face.face_index));
            }
        }

        Ok(())
    }

    /// Number of entries in this catalog.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the catalog contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterates over all stored [`CardEntry`] values.
    pub fn entries(&self) -> impl Iterator<Item = &CardEntry> {
        self.entries.iter()
    }

    /// Looks up a card by Oracle UUID (case-insensitive).
    #[must_use]
    pub fn lookup_by_oracle_id(&self, oracle_id: &str) -> Option<&CardEntry> {
        let key = normalize_oracle_id(oracle_id);
        self.by_oracle_id
            .get(&key)
            .and_then(|&idx| self.entries.get(idx))
    }

    /// Looks up a card by full name or individual face name, returning the
    /// [`CardEntry`] and matched `face_index`.
    #[must_use]
    pub fn lookup_by_name(&self, name: &str) -> Option<(&CardEntry, u8)> {
        let key = canonical_lookup_key(name);
        if let Some(&idx) = self.by_full_key.get(&key) {
            return self.entries.get(idx).map(|entry| (entry, 0));
        }
        if let Some(matches) = self.by_face_key.get(&key)
            && let Some(&(idx, face_index)) = matches.first()
        {
            return self.entries.get(idx).map(|entry| (entry, face_index));
        }
        // Fallback: if given `"A // B"`, try looking up face 0 `"A"`.
        let faces = parse_face_names(name);
        if faces.len() >= 2 {
            let front_key = canonical_lookup_key(&faces[0]);
            if let Some(matches) = self.by_face_key.get(&front_key)
                && let Some(&(idx, face_index)) = matches.first()
            {
                return self.entries.get(idx).map(|entry| (entry, face_index));
            }
        }
        None
    }

    /// Resolves a raw card or face name into a canonical [`CardRef`].
    #[must_use]
    pub fn resolve_card_ref(&self, name: &str) -> Option<CardRef> {
        self.lookup_by_name(name)
            .map(|(entry, face_index)| entry.card_ref(face_index))
    }

    /// Enriches a [`CardRef`] (for example from a name-only engine) with
    /// canonical `full_name`, `face_name`, `face_index`, `layout`, and
    /// `oracle_id` when present in this catalog. Preserves `TokenCopy` layout
    /// while populating the copied card's `oracle_id`.
    #[must_use]
    pub fn enrich_card_ref(&self, card: &CardRef) -> CardRef {
        if let Some(oracle_id) = card.oracle_id.as_deref()
            && let Some(entry) = self.lookup_by_oracle_id(oracle_id)
        {
            let mut resolved = entry.card_ref(card.face_index);
            if card.layout == CardLayout::TokenCopy {
                resolved.layout = CardLayout::TokenCopy;
            }
            return resolved;
        }
        if let Some((entry, face_index)) = self
            .lookup_by_name(&card.face_name)
            .or_else(|| self.lookup_by_name(&card.full_name))
        {
            let mut resolved = entry.card_ref(face_index);
            if card.layout == CardLayout::TokenCopy {
                resolved.layout = CardLayout::TokenCopy;
            }
            return resolved;
        }
        CardRef {
            full_name: normalize_card_name(&card.full_name),
            face_name: normalize_card_name(&card.face_name),
            face_index: card.face_index,
            layout: card.layout,
            oracle_id: card.oracle_id.as_deref().map(normalize_oracle_id),
        }
    }

    /// Computes a deterministic SHA-256 hex digest (`"sha256:<64hex>"`) over
    /// all sorted Oracle IDs in the catalog, suitable for
    /// `HostCapabilities::card_catalog_digest`.
    #[must_use]
    pub fn catalog_digest(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let sorted: BTreeSet<&str> = self
            .entries
            .iter()
            .map(|entry| entry.oracle_id.as_str())
            .collect();
        let mut hasher = Sha256::new();
        hasher.update(b"magic-table/v1/catalog\0");
        for oracle_id in sorted {
            hasher.update(oracle_id.as_bytes());
            hasher.update(b"\n");
        }
        let raw = hasher.finalize();
        let mut out = String::with_capacity(7 + 64);
        out.push_str("sha256:");
        for byte in raw {
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        out
    }
}

#[derive(Deserialize)]
struct ScryfallOracleRecord {
    oracle_id: Option<String>,
    name: String,
    #[serde(default)]
    layout: String,
    #[serde(default)]
    mana_cost: Option<String>,
    #[serde(default)]
    cmc: f64,
    #[serde(default)]
    type_line: String,
    #[serde(default)]
    colors: Vec<String>,
    #[serde(default)]
    power: Option<String>,
    #[serde(default)]
    toughness: Option<String>,
    #[serde(default)]
    card_faces: Vec<ScryfallFaceRecord>,
}

#[derive(Deserialize)]
struct ScryfallFaceRecord {
    name: String,
    #[serde(default)]
    mana_cost: Option<String>,
    #[serde(default)]
    cmc: Option<f64>,
    #[serde(default)]
    type_line: String,
    #[serde(default)]
    colors: Vec<String>,
    #[serde(default)]
    power: Option<String>,
    #[serde(default)]
    toughness: Option<String>,
}

impl ScryfallOracleRecord {
    fn into_entry(self) -> Result<CardEntry, CatalogError> {
        let oracle_id = self.oracle_id.ok_or_else(|| CatalogError::InvalidEntry {
            name: self.name.clone(),
            reason: "missing oracle_id".to_owned(),
        })?;
        let layout = parse_layout_tag(&self.layout);
        let full_name = normalize_card_name(&self.name);
        let is_basic_land = self.type_line.contains("Basic") && self.type_line.contains("Land");
        let mana_value = non_negative_u32(self.cmc);

        let faces = if self.card_faces.is_empty() {
            vec![CardFaceEntry {
                face_name: full_name.clone(),
                face_index: 0,
                mana_cost: self.mana_cost,
                mana_value,
                type_line: self.type_line,
                colors: self.colors,
                power: self.power,
                toughness: self.toughness,
            }]
        } else {
            self.card_faces
                .into_iter()
                .enumerate()
                .map(|(idx, face)| CardFaceEntry {
                    face_name: normalize_card_name(&face.name),
                    face_index: u8::try_from(idx).unwrap_or(u8::MAX),
                    mana_cost: face.mana_cost,
                    mana_value: face.cmc.map_or(mana_value, non_negative_u32),
                    type_line: face.type_line,
                    colors: face.colors,
                    power: face.power,
                    toughness: face.toughness,
                })
                .collect()
        };

        Ok(CardEntry {
            oracle_id: normalize_oracle_id(&oracle_id),
            full_name,
            layout,
            faces,
            is_basic_land,
        })
    }
}

fn non_negative_u32(value: f64) -> u32 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    let rounded = value.round();
    if rounded >= f64::from(u32::MAX) {
        return u32::MAX;
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "value is checked finite, positive, rounded, and bounded below u32::MAX"
    )]
    {
        rounded as u32
    }
}

fn parse_layout_tag(tag: &str) -> CardLayout {
    match tag {
        "split" => CardLayout::Split,
        "adventure" => CardLayout::Adventure,
        "omen" => CardLayout::Omen,
        "modal_dfc" => CardLayout::ModalDfc,
        "transform" | "transforming_dfc" => CardLayout::TransformingDfc,
        "flip" => CardLayout::Flip,
        "room" => CardLayout::Room,
        "meld" => CardLayout::Meld,
        "aftermath" => CardLayout::Aftermath,
        "prepare" => CardLayout::Prepare,
        "token" | "double_faced_token" => CardLayout::Token,
        "token_copy" => CardLayout::TokenCopy,
        "emblem" => CardLayout::Emblem,
        _ => CardLayout::Normal,
    }
}

fn single_face(
    oracle_id: &str,
    name: &str,
    mana_cost: Option<&str>,
    mana_value: u32,
    type_line: &str,
    colors: &[&str],
    pt: Option<(&str, &str)>,
) -> CardEntry {
    let is_basic_land = type_line.contains("Basic") && type_line.contains("Land");
    CardEntry {
        oracle_id: oracle_id.to_owned(),
        full_name: name.to_owned(),
        layout: CardLayout::Normal,
        faces: vec![CardFaceEntry {
            face_name: name.to_owned(),
            face_index: 0,
            mana_cost: mana_cost.map(ToOwned::to_owned),
            mana_value,
            type_line: type_line.to_owned(),
            colors: colors.iter().map(|c| (*c).to_owned()).collect(),
            power: pt.map(|(p, _)| p.to_owned()),
            toughness: pt.map(|(_, t)| t.to_owned()),
        }],
        is_basic_land,
    }
}

fn two_face(
    oracle_id: &str,
    full_name: &str,
    layout: CardLayout,
    front: CardFaceEntry,
    back: CardFaceEntry,
) -> CardEntry {
    CardEntry {
        oracle_id: oracle_id.to_owned(),
        full_name: full_name.to_owned(),
        layout,
        faces: vec![front, back],
        is_basic_land: false,
    }
}

fn face(
    face_name: &str,
    face_index: u8,
    mana_cost: Option<&str>,
    mana_value: u32,
    type_line: &str,
    colors: &[&str],
    pt: Option<(&str, &str)>,
) -> CardFaceEntry {
    CardFaceEntry {
        face_name: face_name.to_owned(),
        face_index,
        mana_cost: mana_cost.map(ToOwned::to_owned),
        mana_value,
        type_line: type_line.to_owned(),
        colors: colors.iter().map(|c| (*c).to_owned()).collect(),
        power: pt.map(|(p, _)| p.to_owned()),
        toughness: pt.map(|(_, t)| t.to_owned()),
    }
}

fn builtin_entries() -> Vec<CardEntry> {
    vec![
        // Basic lands
        single_face(
            "bc71ebf6-2056-41f7-be35-b2e5c34afa99",
            "Plains",
            None,
            0,
            "Basic Land — Plains",
            &[],
            None,
        ),
        single_face(
            "b2c6aa39-2d2a-459c-a555-fb48ba993373",
            "Island",
            None,
            0,
            "Basic Land — Island",
            &[],
            None,
        ),
        single_face(
            "56719f6a-1a6c-4c0a-8d21-18f7d7350b68",
            "Swamp",
            None,
            0,
            "Basic Land — Swamp",
            &[],
            None,
        ),
        single_face(
            "a3fb7228-e76b-4e96-a40e-20b5fed75685",
            "Mountain",
            None,
            0,
            "Basic Land — Mountain",
            &[],
            None,
        ),
        single_face(
            "b34bb2dc-c1af-4d77-b0b3-a0fb342a5fc6",
            "Forest",
            None,
            0,
            "Basic Land — Forest",
            &[],
            None,
        ),
        single_face(
            "05c83847-2a0e-4d5e-b922-d6496e676a29",
            "Wastes",
            None,
            0,
            "Basic Land",
            &[],
            None,
        ),
        // Classic spells & creatures
        single_face(
            "4457ed35-7c10-48c8-9776-456485fdf070",
            "Lightning Bolt",
            Some("{R}"),
            1,
            "Instant",
            &["R"],
            None,
        ),
        single_face(
            "041a8474-5e1e-4b92-8558-595f2e647292",
            "Shock",
            Some("{R}"),
            1,
            "Instant",
            &["R"],
            None,
        ),
        single_face(
            "14c8f55d-d177-4c25-a931-ebeb9e6062a0",
            "Grizzly Bears",
            Some("{1}{G}"),
            2,
            "Creature — Bear",
            &["G"],
            Some(("2", "2")),
        ),
        single_face(
            "57343f71-049f-4c72-bf80-7809a1e3e8ce",
            "Goblin Guide",
            Some("{R}"),
            1,
            "Creature — Goblin Scout",
            &["R"],
            Some(("2", "2")),
        ),
        single_face(
            "d4f0199b-5741-4f5a-b43d-83400a985f70",
            "Monastery Swiftspear",
            Some("{R}"),
            1,
            "Creature — Human Monk",
            &["R"],
            Some(("1", "2")),
        ),
        single_face(
            "2f6c2e41-2d8a-4e28-9210-3a6cf7c5e17d",
            "Savannah Lions",
            Some("{W}"),
            1,
            "Creature — Cat",
            &["W"],
            Some(("2", "1")),
        ),
        single_face(
            "a9fb0706-e65b-4239-b516-4f5d24c94b76",
            "Llanowar Elves",
            Some("{G}"),
            1,
            "Creature — Elf Druid",
            &["G"],
            Some(("1", "1")),
        ),
        single_face(
            "d3a0b660-358c-41bd-9cd2-41fbf3491b1a",
            "Birds of Paradise",
            Some("{G}"),
            1,
            "Creature — Bird",
            &["G"],
            Some(("0", "1")),
        ),
        single_face(
            "cc187110-1148-4090-bbb8-e205694a39f5",
            "Counterspell",
            Some("{U}{U}"),
            2,
            "Instant",
            &["U"],
            None,
        ),
        single_face(
            "394c6de5-7957-4a0b-a6b9-ee0c707cd022",
            "Swords to Plowshares",
            Some("{W}"),
            1,
            "Instant",
            &["W"],
            None,
        ),
        single_face(
            "d57a880b-2652-4479-a6d2-23c1b86985e5",
            "Path to Exile",
            Some("{W}"),
            1,
            "Instant",
            &["W"],
            None,
        ),
        single_face(
            "9f0d8255-821f-4794-8284-828b775c1824",
            "Thoughtseize",
            Some("{B}"),
            1,
            "Sorcery",
            &["B"],
            None,
        ),
        single_face(
            "53f7c868-b03e-4fc2-8dcf-a75bbfa3272b",
            "Brainstorm",
            Some("{U}"),
            1,
            "Instant",
            &["U"],
            None,
        ),
        single_face(
            "68954295-54e3-4303-a6bc-fc4547a4e3a3",
            "Ponder",
            Some("{U}"),
            1,
            "Sorcery",
            &["U"],
            None,
        ),
        single_face(
            "f8c9a92a-25e4-49d0-9423-39d7c5c9460e",
            "Opt",
            Some("{U}"),
            1,
            "Instant",
            &["U"],
            None,
        ),
        single_face(
            "d2a2f158-7c18-4d6e-8c9d-4d04967549a6",
            "Consider",
            Some("{U}"),
            1,
            "Instant",
            &["U"],
            None,
        ),
        single_face(
            "53f06e69-2422-4a2b-a217-b5b31a58a349",
            "Dark Ritual",
            Some("{B}"),
            1,
            "Instant",
            &["B"],
            None,
        ),
        single_face(
            "9f52b29d-1a95-4d9f-a9c4-8f357c91f1f2",
            "Fatal Push",
            Some("{B}"),
            1,
            "Instant",
            &["B"],
            None,
        ),
        single_face(
            "63c1ac21-e3d8-40c2-8c09-3f31c829b45c",
            "Giant Growth",
            Some("{G}"),
            1,
            "Instant",
            &["G"],
            None,
        ),
        single_face(
            "4335913c-96f1-49d3-8d95-830c9808a0b9",
            "Mogg Fanatic",
            Some("{R}"),
            1,
            "Creature — Goblin",
            &["R"],
            Some(("1", "1")),
        ),
        single_face(
            "68b7a5e8-6714-4d6f-9829-39e5d1f3a41d",
            "Pithing Needle",
            Some("{1}"),
            1,
            "Artifact",
            &[],
            None,
        ),
        single_face(
            "f2c4e244-224c-4821-81a3-e20f242c66d8",
            "Cavern of Souls",
            None,
            0,
            "Land",
            &[],
            None,
        ),
        single_face(
            "5b52130f-65a5-4628-9217-c3b9f58f48c0",
            "Banishing Light",
            Some("{2}{W}"),
            3,
            "Enchantment",
            &["W"],
            None,
        ),
        single_face(
            "0b528c68-2b9f-4e8a-97d6-0f4bc1c811bc",
            "Courser of Kruphix",
            Some("{1}{G}{G}"),
            3,
            "Enchantment Creature — Centaur",
            &["G"],
            Some(("2", "4")),
        ),
        single_face(
            "63c31d19-28b4-403e-8f56-85f0e25f7c27",
            "Sol Ring",
            Some("{1}"),
            1,
            "Artifact",
            &[],
            None,
        ),
        single_face(
            "c1c8f92e-2c71-4098-b59c-2189f4e2a50d",
            "Arcane Signet",
            Some("{2}"),
            2,
            "Artifact",
            &[],
            None,
        ),
        single_face(
            "8d92b7e5-8243-4f16-a0d1-6f3599a4c561",
            "Serra Angel",
            Some("{3}{W}{W}"),
            5,
            "Creature — Angel",
            &["W"],
            Some(("4", "4")),
        ),
        single_face(
            "7c5a1892-1934-4a57-a927-46c9b048d3a9",
            "Shivan Dragon",
            Some("{4}{R}{R}"),
            6,
            "Creature — Dragon",
            &["R"],
            Some(("5", "5")),
        ),
        single_face(
            "0e4f9a3e-1f6d-40f2-920c-85a47d112d1a",
            "Wrath of God",
            Some("{2}{W}{W}"),
            4,
            "Sorcery",
            &["W"],
            None,
        ),
        single_face(
            "8b9c48d1-835f-41f8-9c3d-194a53d91b88",
            "Teferi, Time Raveler",
            Some("{1}{W}{U}"),
            3,
            "Legendary Planeswalker — Teferi",
            &["W", "U"],
            None,
        ),
        single_face(
            "c894b3b8-19d7-4f86-9972-f92e8513b1c2",
            "Sheoldred, the Apocalypse",
            Some("{2}{B}{B}"),
            4,
            "Legendary Creature — Phyrexian Praetor",
            &["B"],
            Some(("4", "5")),
        ),
        single_face(
            "e11a6189-3f41-4c29-b4d0-6f4421a8e41b",
            "Goblin Menacer",
            Some("{1}{R}"),
            2,
            "Creature — Goblin Warrior",
            &["R"],
            Some(("3", "2")),
        ),
        single_face(
            "26f5e8c2-1c89-4242-b458-7b02c2d9a940",
            "Mindslaver",
            Some("{6}"),
            6,
            "Legendary Artifact",
            &[],
            None,
        ),
        single_face(
            "a09a43d2-8a74-415d-8854-0771ef3c431f",
            "Willbender",
            Some("{1}{U}"),
            2,
            "Creature — Human Wizard",
            &["U"],
            Some(("1", "2")),
        ),
        // Multi-face cards covering every major CardLayout
        two_face(
            "f7a21b16-4f3b-4267-8483-5324c38e8329",
            "Bonecrusher Giant // Stomp",
            CardLayout::Adventure,
            face(
                "Bonecrusher Giant",
                0,
                Some("{2}{R}"),
                3,
                "Creature — Giant",
                &["R"],
                Some(("4", "3")),
            ),
            face(
                "Stomp",
                1,
                Some("{1}{R}"),
                2,
                "Instant — Adventure",
                &["R"],
                None,
            ),
        ),
        two_face(
            "2a19d57e-1e37-4360-90b5-1a575b0e91a4",
            "Fire // Ice",
            CardLayout::Split,
            face("Fire", 0, Some("{1}{R}"), 2, "Instant", &["R"], None),
            face("Ice", 1, Some("{1}{U}"), 2, "Instant", &["U"], None),
        ),
        two_face(
            "7e91c514-6b20-4169-a081-94b3e035e28d",
            "Wear // Tear",
            CardLayout::Split,
            face("Wear", 0, Some("{1}{R}"), 2, "Instant", &["R"], None),
            face("Tear", 1, Some("{W}"), 1, "Instant", &["W"], None),
        ),
        two_face(
            "edd531b9-f615-4399-8c8c-1c5e18c4acbf",
            "Delver of Secrets // Insectile Aberration",
            CardLayout::TransformingDfc,
            face(
                "Delver of Secrets",
                0,
                Some("{U}"),
                1,
                "Creature — Human Wizard",
                &["U"],
                Some(("1", "1")),
            ),
            face(
                "Insectile Aberration",
                1,
                None,
                1,
                "Creature — Human Insect",
                &["U"],
                Some(("3", "2")),
            ),
        ),
        two_face(
            "8e6f3149-1895-4c36-9f64-4821a72a61c5",
            "Fable of the Mirror-Breaker // Reflection of Kiki-Jiki",
            CardLayout::TransformingDfc,
            face(
                "Fable of the Mirror-Breaker",
                0,
                Some("{2}{R}"),
                3,
                "Enchantment — Saga",
                &["R"],
                None,
            ),
            face(
                "Reflection of Kiki-Jiki",
                1,
                None,
                3,
                "Enchantment Creature — Goblin Shaman",
                &["R"],
                Some(("2", "2")),
            ),
        ),
        two_face(
            "b83e9f31-145c-41a6-a32f-f5a67617d20e",
            "Shatterskull Smashing // Shatterskull, the Hammer Pass",
            CardLayout::ModalDfc,
            face(
                "Shatterskull Smashing",
                0,
                Some("{X}{R}{R}"),
                2,
                "Sorcery",
                &["R"],
                None,
            ),
            face(
                "Shatterskull, the Hammer Pass",
                1,
                None,
                0,
                "Land",
                &[],
                None,
            ),
        ),
        two_face(
            "c3a44c8e-9a8d-4690-a791-3e21b60f13c5",
            "Commit // Memory",
            CardLayout::Aftermath,
            face("Commit", 0, Some("{3}{U}"), 4, "Instant", &["U"], None),
            face(
                "Memory",
                1,
                Some("{4}{U}{U}"),
                6,
                "Sorcery — Aftermath",
                &["U"],
                None,
            ),
        ),
        two_face(
            "3b1c074a-7250-445e-9096-14449c749d85",
            "Nezumi Shortfang // Stabwhisker the Odious",
            CardLayout::Flip,
            face(
                "Nezumi Shortfang",
                0,
                Some("{1}{B}"),
                2,
                "Creature — Rat Rogue",
                &["B"],
                Some(("1", "1")),
            ),
            face(
                "Stabwhisker the Odious",
                1,
                None,
                2,
                "Legendary Creature — Rat Shaman",
                &["B"],
                Some(("3", "3")),
            ),
        ),
        CardEntry {
            oracle_id: "5c2d9a4a-4b11-4895-82a1-f8e9f82b5911".to_owned(),
            full_name: "Treasure".to_owned(),
            layout: CardLayout::Token,
            faces: vec![face(
                "Treasure",
                0,
                None,
                0,
                "Token Artifact — Treasure",
                &[],
                None,
            )],
            is_basic_land: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_single_and_multiface_cards_by_full_or_face_name() {
        let catalog = CardCatalog::builtin();

        let bolt = catalog
            .resolve_card_ref("lightning bolt")
            .expect("resolve bolt");
        assert_eq!(bolt.full_name, "Lightning Bolt");
        assert_eq!(bolt.face_name, "Lightning Bolt");
        assert_eq!(bolt.face_index, 0);
        assert_eq!(bolt.layout, CardLayout::Normal);
        assert!(bolt.oracle_id.is_some());

        let bears = catalog
            .resolve_card_ref("Grizzly Bears")
            .expect("resolve bears");
        assert_eq!(
            bears.oracle_id.as_deref(),
            Some("14c8f55d-d177-4c25-a931-ebeb9e6062a0")
        );

        let stomp = catalog.resolve_card_ref("Stomp").expect("resolve stomp");
        assert_eq!(stomp.full_name, "Bonecrusher Giant // Stomp");
        assert_eq!(stomp.face_name, "Stomp");
        assert_eq!(stomp.face_index, 1);
        assert_eq!(stomp.layout, CardLayout::Adventure);

        let giant = catalog
            .resolve_card_ref("Bonecrusher Giant // Stomp")
            .expect("resolve adventure full name");
        assert_eq!(giant.face_name, "Bonecrusher Giant");
        assert_eq!(giant.face_index, 0);
        assert_eq!(giant.oracle_id, stomp.oracle_id);

        let ice = catalog
            .resolve_card_ref("Ice")
            .expect("resolve split right");
        assert_eq!(ice.full_name, "Fire // Ice");
        assert_eq!(ice.face_index, 1);
        assert_eq!(ice.layout, CardLayout::Split);
    }

    #[test]
    fn enriches_name_only_and_token_copy_card_refs() {
        let catalog = CardCatalog::builtin();
        let raw = CardRef {
            full_name: "Stomp".to_owned(),
            face_name: "Stomp".to_owned(),
            face_index: 0,
            layout: CardLayout::Normal,
            oracle_id: None,
        };
        let enriched = catalog.enrich_card_ref(&raw);
        assert_eq!(enriched.full_name, "Bonecrusher Giant // Stomp");
        assert_eq!(enriched.face_index, 1);
        assert_eq!(enriched.layout, CardLayout::Adventure);
        assert!(enriched.oracle_id.is_some());

        let token_copy = CardRef {
            full_name: "Grizzly Bears".to_owned(),
            face_name: "Grizzly Bears".to_owned(),
            face_index: 0,
            layout: CardLayout::TokenCopy,
            oracle_id: None,
        };
        let enriched_token = catalog.enrich_card_ref(&token_copy);
        assert_eq!(enriched_token.layout, CardLayout::TokenCopy);
        assert!(enriched_token.oracle_id.is_some());
    }

    #[test]
    fn loads_scryfall_oracle_json_and_computes_deterministic_digest() {
        let sample = r#"[
            {
                "oracle_id": "11111111-2222-3333-4444-555555555555",
                "name": "Example Split // Example Back",
                "layout": "split",
                "cmc": 3.0,
                "card_faces": [
                    { "name": "Example Split", "mana_cost": "{1}{R}", "cmc": 2.0, "type_line": "Instant", "colors": ["R"] },
                    { "name": "Example Back", "mana_cost": "{U}", "cmc": 1.0, "type_line": "Instant", "colors": ["U"] }
                ]
            }
        ]"#;
        let catalog = CardCatalog::from_json_str(sample).expect("load json");
        assert_eq!(catalog.len(), 1);
        let back = catalog
            .resolve_card_ref("Example Back")
            .expect("resolve back");
        assert_eq!(back.face_index, 1);
        assert_eq!(back.layout, CardLayout::Split);
        let digest = catalog.catalog_digest();
        assert!(digest.starts_with("sha256:"));
        assert_eq!(digest.len(), 7 + 64);
    }
}
