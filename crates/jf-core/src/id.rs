//! Jellyfin identifiers.
//!
//! Jellyfin serialises GUIDs in "N" format: 32 lowercase hex digits with no
//! dashes. Clients compare ids as strings, so every id we emit must use it.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

/// A GUID that serialises the way Jellyfin clients expect.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct JfId(pub Uuid);

impl JfId {
    /// A new random id.
    #[must_use]
    pub fn new_random() -> Self {
        Self(Uuid::new_v4())
    }

    /// The all-zero id Jellyfin uses for "none".
    #[must_use]
    pub const fn nil() -> Self {
        Self(Uuid::nil())
    }

    /// The id in Jellyfin's "N" format.
    #[must_use]
    pub fn to_n(&self) -> String {
        self.0.simple().to_string()
    }
}

impl fmt::Display for JfId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.simple())
    }
}

impl fmt::Debug for JfId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JfId({})", self.0.simple())
    }
}

impl FromStr for JfId {
    type Err = uuid::Error;

    /// Accepts both "N" format and the dashed format, as Jellyfin does.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s.trim()).map(Self)
    }
}

impl From<Uuid> for JfId {
    fn from(value: Uuid) -> Self {
        Self(value)
    }
}

impl Serialize for JfId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_n())
    }
}

impl<'de> Deserialize<'de> for JfId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialises_in_n_format() {
        let id: JfId = "6f3c2a1e-0b4d-4c5e-9f8a-7b6c5d4e3f2a".parse().unwrap();
        assert_eq!(
            serde_json::to_string(&id).unwrap(),
            "\"6f3c2a1e0b4d4c5e9f8a7b6c5d4e3f2a\""
        );
    }

    #[test]
    fn parses_both_formats() {
        let a: JfId = "6f3c2a1e0b4d4c5e9f8a7b6c5d4e3f2a".parse().unwrap();
        let b: JfId = "6f3c2a1e-0b4d-4c5e-9f8a-7b6c5d4e3f2a".parse().unwrap();
        assert_eq!(a, b);
    }
}
