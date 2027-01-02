//! Keep the wire budget identical for stdio, WebSocket, and embedded hosts.
use std::collections::BTreeMap;
use std::io::{self, Write};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

type Extensions = BTreeMap<String, serde_json::Value>;

/// Count compact JSON bytes, including escaping, without a second payload buffer.
#[derive(Default)]
struct Budget(usize);

impl Write for Budget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > crate::MAX_EXTENSIONS_BYTES - self.0 {
            return Err(io::Error::other("extensions_too_large"));
        }
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn serialize<S: Serializer>(
    value: &Extensions,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serde_json::to_writer(Budget::default(), value).map_err(serde::ser::Error::custom)?;
    value.serialize(serializer)
}

pub(super) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Extensions, D::Error> {
    let value = Extensions::deserialize(deserializer)?;
    serde_json::to_writer(Budget::default(), &value).map_err(serde::de::Error::custom)?;
    Ok(value)
}
