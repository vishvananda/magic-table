#![forbid(clippy::wildcard_enum_match_arm)]

//! Canonical card-name normalization, diacritic folding, and multi-face name
//! parsing (`design/protocol.md` §1.3).

use unicode_normalization::UnicodeNormalization;

/// Normalizes a raw Magic card name into canonical NFC form:
/// - Applies Unicode NFC normalization
/// - Normalizes typographic quotes/apostrophes to ASCII equivalents
/// - Collapses consecutive whitespace into single ASCII spaces
/// - Normalizes split-card separators (`"/"`, `"//"`, `" / "`, `" // "`) into `" // "`
#[must_use]
pub fn normalize_card_name(input: &str) -> String {
    let nfc: String = input.nfc().collect();
    let mut cleaned = String::with_capacity(nfc.len());
    let mut last_was_space = true;

    for ch in nfc.chars() {
        let mapped = match ch {
            '\u{2018}' | '\u{2019}' | '\u{02BC}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            '\u{2013}' | '\u{2014}' => '-',
            c if c.is_whitespace() => ' ',
            other => other,
        };
        if mapped == ' ' {
            if !last_was_space {
                cleaned.push(' ');
                last_was_space = true;
            }
        } else {
            cleaned.push(mapped);
            last_was_space = false;
        }
    }

    let trimmed = cleaned.trim();
    if trimmed.contains("//") {
        let parts: Vec<&str> = trimmed
            .split("//")
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() >= 2 {
            return parts.join(" // ");
        }
    } else if trimmed.contains(" / ") {
        let parts: Vec<&str> = trimmed
            .split(" / ")
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() >= 2 {
            return parts.join(" // ");
        }
    }

    trimmed.to_owned()
}

/// Computes a case-insensitive, diacritic-folded lookup key for O(1) index
/// matching (e.g., `"Lim-Dûl's Vault"` and `"lim-dul's vault"` produce the
/// same key; `"Æther Vial"` and `"aether vial"` produce the same key).
#[must_use]
pub fn canonical_lookup_key(input: &str) -> String {
    let normalized = normalize_card_name(input);
    let mut out = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        match ch {
            'Æ' | 'æ' => out.push_str("ae"),
            'Œ' | 'œ' => out.push_str("oe"),
            'ß' => out.push_str("ss"),
            other => {
                for decomposed in other.nfd() {
                    if !is_combining_mark(decomposed) {
                        for lower in decomposed.to_lowercase() {
                            out.push(lower);
                        }
                    }
                }
            }
        }
    }
    out
}

/// Splits a full card name (such as `"Bonecrusher Giant // Stomp"` or
/// `"Fire // Ice"`) into canonical normalized individual face names.
#[must_use]
pub fn parse_face_names(full_name: &str) -> Vec<String> {
    let normalized = normalize_card_name(full_name);
    if normalized.is_empty() {
        return Vec::new();
    }
    normalized
        .split(" // ")
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Normalizes an Oracle UUID into trimmed lowercase ASCII form.
#[must_use]
pub fn normalize_oracle_id(oracle_id: &str) -> String {
    oracle_id.trim().to_ascii_lowercase()
}

const fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_whitespace_quotes_and_split_separators() {
        assert_eq!(
            normalize_card_name("  Bonecrusher   Giant//Stomp "),
            "Bonecrusher Giant // Stomp"
        );
        assert_eq!(normalize_card_name("Fire / Ice"), "Fire // Ice");
        assert_eq!(normalize_card_name("Urza\u{2019}s   Saga"), "Urza's Saga");
    }

    #[test]
    fn canonical_key_folds_diacritics_and_ligatures() {
        assert_eq!(
            canonical_lookup_key("Lim-Dûl's Vault"),
            canonical_lookup_key("lim-dul's vault")
        );
        assert_eq!(
            canonical_lookup_key("Æther Vial"),
            canonical_lookup_key("Aether Vial")
        );
        assert_eq!(
            canonical_lookup_key("Séance"),
            canonical_lookup_key("seance")
        );
    }

    #[test]
    fn parses_single_and_multi_face_names() {
        assert_eq!(parse_face_names("Lightning Bolt"), vec!["Lightning Bolt"]);
        assert_eq!(
            parse_face_names("Bonecrusher Giant // Stomp"),
            vec!["Bonecrusher Giant", "Stomp"]
        );
        assert_eq!(
            parse_face_names("Shatterskull Smashing / Shatterskull, the Hammer Pass"),
            vec!["Shatterskull Smashing", "Shatterskull, the Hammer Pass"]
        );
    }
}
