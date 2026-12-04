//! Case-insensitive query strings.
//!
//! Jellyfin's ASP.NET binding ignores the case of query names, and clients
//! rely on it: Jellyfin Web sends `ParentId`, Swiftfin `parentId`, others
//! `parentid`. Lists come comma-separated or as repeated names.

use std::collections::HashMap;
use std::convert::Infallible;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use jf_core::id::JfId;

use crate::error::ApiError;

/// Query parameters keyed by lowercased name.
#[derive(Debug, Clone, Default)]
pub struct Q(HashMap<String, Vec<String>>);

impl<S: Send + Sync> FromRequestParts<S> for Q {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(Self::parse(parts.uri.query().unwrap_or("")))
    }
}

impl Q {
    #[must_use]
    pub fn parse(query: &str) -> Self {
        let mut map: HashMap<String, Vec<String>> = HashMap::new();
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let k = crate::auth::percent_decode(k).to_ascii_lowercase();
            map.entry(k)
                .or_default()
                .push(crate::auth::percent_decode(v));
        }
        Self(map)
    }

    /// The first value of `name`, if present and not empty.
    #[must_use]
    pub fn str(&self, name: &str) -> Option<&str> {
        self.0
            .get(&name.to_ascii_lowercase())
            .and_then(|v| v.first())
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    /// Every value of `name`, splitting commas (and `|`, which some
    /// clients use for item types).
    #[must_use]
    pub fn list(&self, name: &str) -> Vec<String> {
        self.0
            .get(&name.to_ascii_lowercase())
            .into_iter()
            .flatten()
            .flat_map(|v| v.split([',', '|']))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// Every value of `name`, splitting only on `|`: for names that may
    /// hold commas, such as artists ("Crosby, Stills & Nash").
    #[must_use]
    pub fn pipe_list(&self, name: &str) -> Vec<String> {
        self.0
            .get(&name.to_ascii_lowercase())
            .into_iter()
            .flatten()
            .flat_map(|v| v.split('|'))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    }

    #[must_use]
    pub fn bool(&self, name: &str) -> Option<bool> {
        self.str(name)
            .and_then(|s| match s.to_ascii_lowercase().as_str() {
                "true" | "1" => Some(true),
                "false" | "0" => Some(false),
                _ => None,
            })
    }

    #[must_use]
    pub fn int<T: std::str::FromStr>(&self, name: &str) -> Option<T> {
        self.str(name).and_then(|s| s.parse().ok())
    }

    /// An id parameter. A malformed id is a bad request, not "absent".
    ///
    /// # Errors
    /// If the value is present but not an id.
    pub fn id(&self, name: &str) -> Result<Option<JfId>, ApiError> {
        self.str(name)
            .map(|s| {
                s.parse()
                    .map_err(|_| ApiError::BadRequest(format!("invalid {name}")))
            })
            .transpose()
    }

    /// This query with `name` set to `value`, replacing what the client sent.
    #[must_use]
    pub fn with(mut self, name: &str, value: &str) -> Self {
        self.0
            .insert(name.to_ascii_lowercase(), vec![value.to_owned()]);
        self
    }

    /// Ids from a list parameter; malformed ones are skipped.
    #[must_use]
    pub fn ids(&self, name: &str) -> Vec<JfId> {
        self.list(name)
            .iter()
            .filter_map(|s| s.parse().ok())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_ignore_case_and_lists_split() {
        let q = Q::parse(
            "ParentId=abc&includeItemTypes=Movie,Series&IncludeItemTypes=Episode&Limit=5&x=",
        );
        assert_eq!(q.str("parentid"), Some("abc"));
        assert_eq!(q.list("IncludeItemTypes"), ["Movie", "Series", "Episode"]);
        assert_eq!(q.int::<u32>("limit"), Some(5));
        assert_eq!(q.str("x"), None);
        assert!(q.id("ParentId").is_err());
        let q = Q::parse("Artists=Crosby%2C%20Stills%20%26%20Nash%7CABBA");
        assert_eq!(q.pipe_list("artists"), ["Crosby, Stills & Nash", "ABBA"]);
    }
}
