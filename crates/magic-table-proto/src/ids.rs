#![forbid(clippy::wildcard_enum_match_arm)]

//! Wire-safe identifiers and CR 400.7 per-viewer opaque handles.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// Zero-based player seat index (`0..max_seats`).
///
/// Serializes as a JSON integer (`0`) in value positions and as a decimal
/// string (`"0"`) when used as a JSON object map key (`BTreeMap<SeatId, _>`).
/// Deserialization accepts both integer and decimal-string representations so
/// internally tagged enum envelopes (`#[serde(tag = "type")]`) deserialize
/// `BTreeMap<SeatId, _>` cleanly through `serde`'s buffered `Content` layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct SeatId(pub u8);

impl<'de> Deserialize<'de> for SeatId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = SeatId;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a seat index (u8 integer or decimal string key)")
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                u8::try_from(value)
                    .map(SeatId)
                    .map_err(|_| E::custom(format!("seat index out of u8 range: {value}")))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                u8::try_from(value)
                    .map(SeatId)
                    .map_err(|_| E::custom(format!("seat index out of u8 range: {value}")))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                value
                    .parse::<u8>()
                    .map(SeatId)
                    .map_err(|_| E::custom(format!("invalid seat index key: '{value}'")))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// Opaque server-minted choice identifier valid within one `DecisionPrompt`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChoiceId(pub String);

/// Opaque server-minted interaction identifier fencing a `DecisionAnswer` to a
/// specific `DecisionPrompt`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InteractionId(pub String);

/// CR 400.7 per-viewer opaque object handle (`u64` internally, fixed 18-byte
/// `"o_<16 lowercase hex>"` wire format to avoid IEEE-754 53-bit truncation in
/// JSON consumers and heap allocations on hot paths).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjHandle(u64);

/// Parse error returned when decoding an invalid [`ObjHandle`] string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjHandleParseError {
    /// Expected exactly 18 ASCII bytes beginning with `"o_"`.
    InvalidFormat,
    /// One or more hex digits were not lowercase hexadecimal (`0-9`, `a-f`).
    InvalidHexDigit,
}

impl fmt::Display for ObjHandleParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat => f.write_str("object handle must have form o_<16 lowercase hex>"),
            Self::InvalidHexDigit => f.write_str("object handle must contain lowercase hex digits"),
        }
    }
}

impl std::error::Error for ObjHandleParseError {}

impl ObjHandle {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    /// Constructs a handle from its raw 64-bit keyed value.
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// Returns the raw 64-bit value for zero-allocation map lookups.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Formats the handle into an exact 18-byte ASCII stack buffer.
    #[must_use]
    pub fn to_ascii_bytes(self) -> [u8; 18] {
        let mut out = [0u8; 18];
        out[0] = b'o';
        out[1] = b'_';
        let bytes = self.0.to_be_bytes();
        for (idx, byte) in bytes.into_iter().enumerate() {
            out[2 + idx * 2] = Self::HEX[usize::from(byte >> 4)];
            out[3 + idx * 2] = Self::HEX[usize::from(byte & 0x0f)];
        }
        out
    }
}

impl fmt::Display for ObjHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let buf = self.to_ascii_bytes();
        let text = std::str::from_utf8(&buf).unwrap_or("o_0000000000000000");
        f.write_str(text)
    }
}

impl fmt::Debug for ObjHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjHandle({self})")
    }
}

impl FromStr for ObjHandle {
    type Err = ObjHandleParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = s.as_bytes();
        if bytes.len() != 18 || bytes[0] != b'o' || bytes[1] != b'_' {
            return Err(ObjHandleParseError::InvalidFormat);
        }
        let mut value: u64 = 0;
        for &b in &bytes[2..] {
            let nibble = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                _ => return Err(ObjHandleParseError::InvalidHexDigit),
            };
            value = (value << 4) | u64::from(nibble);
        }
        Ok(Self(value))
    }
}

impl Serialize for ObjHandle {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let buf = self.to_ascii_bytes();
        let text = std::str::from_utf8(&buf).unwrap_or("o_0000000000000000");
        serializer.serialize_str(text)
    }
}

impl<'de> Deserialize<'de> for ObjHandle {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl de::Visitor<'_> for Visitor {
            type Value = ObjHandle;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object handle string of the form o_<16 lowercase hex>")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                ObjHandle::from_str(value).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(Visitor)
    }
}

/// Target reference used on stack items, events, damage, and target candidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TargetRef {
    /// Targets a player seat.
    Player {
        /// Target seat index.
        seat: SeatId,
    },
    /// Targets a permanent, spell, stack ability, or card object.
    Object {
        /// Target object handle.
        handle: ObjHandle,
    },
}

/// Valid combat attack destination (CR 508.1b: player, planeswalker, or battle).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AttackTargetRef {
    /// Attacking a defending player directly.
    Player {
        /// Defending seat.
        seat: SeatId,
    },
    /// Attacking a planeswalker permanent.
    Planeswalker {
        /// Planeswalker permanent handle.
        handle: ObjHandle,
    },
    /// Attacking a battle permanent.
    Battle {
        /// Battle permanent handle.
        handle: ObjHandle,
    },
}
