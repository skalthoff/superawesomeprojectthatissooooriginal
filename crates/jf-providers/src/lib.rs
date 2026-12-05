//! Internet metadata for jellyfin-rs.
//!
//! - [`tmdb`]: movies, series, seasons and episodes from The Movie Database.
//! - [`musicbrainz`]: albums and artists from MusicBrainz.
//! - [`coverart`]: album covers from the Cover Art Archive.
//! - [`discogs`]: artist photos and biographies from Discogs (needs a token).
//! - [`images`]: downloading artwork once into a local store.
//! - [`listenbrainz`]: similar artists and listening popularity, for
//!   music recommendations.
//!
//! Every client shares one [`http::Http`], which spaces requests to keep to
//! each service's rate limit. Lookups return a [`RemoteMetadata`]; deciding
//! what to keep (locked fields, NFO files, metadata imported from Jellyfin)
//! is the caller's job.

pub mod coverart;
pub mod discogs;
pub mod http;
pub mod images;
pub mod listenbrainz;
pub mod musicbrainz;
pub mod tmdb;

use std::collections::BTreeMap;

use chrono::NaiveDate;
use jf_core::config::{Config, Secret};
use serde::{Deserialize, Serialize};

/// Errors talking to a metadata service.
#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("{url} answered {status}")]
    Status { status: u16, url: String },
    #[error("unexpected response from {url}: {source}")]
    Decode {
        url: String,
        source: serde_json::Error,
    },
    #[error("image from {url} rejected: {reason}")]
    BadImage { url: String, reason: String },
    #[error("could not store image: {0}")]
    Io(#[from] std::io::Error),
}

impl ProviderError {
    /// The service refused our credentials (bad or missing API key).
    #[must_use]
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Status { status: 401, .. })
    }
}

/// The configured providers. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Providers {
    pub tmdb: Option<tmdb::Tmdb>,
    pub musicbrainz: Option<musicbrainz::MusicBrainz>,
    pub coverart: Option<coverart::CoverArt>,
    pub discogs: Option<discogs::Discogs>,
    pub images: images::ImageStore,
    /// Backdrops downloaded per item.
    pub max_backdrops: usize,
}

impl Providers {
    /// Build the providers the config enables. `None` when internet
    /// metadata is turned off.
    ///
    /// # Errors
    /// If the HTTP client can't be built.
    pub fn from_config(config: &Config) -> Result<Option<Self>, ProviderError> {
        let m = &config.metadata;
        if !m.enabled {
            return Ok(None);
        }
        let http = http::Http::new()?;
        Ok(Some(Self::with_http(config, http)))
    }

    /// As [`Providers::from_config`], over a given client.
    #[must_use]
    pub fn with_http(config: &Config, http: http::Http) -> Self {
        let m = &config.metadata;
        let set = |s: &Option<Secret>| {
            s.as_ref()
                .map(|k| k.expose().trim().to_owned())
                .filter(|k| !k.is_empty())
        };
        // The v4 read token wins: it works for every endpoint we use.
        let tmdb = match (set(&m.tmdb_read_token), set(&m.tmdb_api_key)) {
            (Some(token), _) => Some(tmdb::Tmdb::with_read_token(http.clone(), token)),
            (None, Some(key)) => Some(tmdb::Tmdb::new(http.clone(), key)),
            (None, None) => None,
        };
        let musicbrainz = m.musicbrainz.then(|| {
            let mb = musicbrainz::MusicBrainz::new(http.clone());
            match &m.musicbrainz_url {
                Some(u) => mb.with_base(u.trim_end_matches('/')),
                None => mb,
            }
        });
        let coverart = m.musicbrainz.then(|| coverart::CoverArt::new(http.clone()));
        let discogs = m
            .discogs_token
            .as_ref()
            .filter(|t| !t.expose().trim().is_empty())
            .map(|t| discogs::Discogs::new(http.clone(), t.expose()));
        Self {
            tmdb,
            musicbrainz,
            coverart,
            discogs,
            images: images::ImageStore::new(http, config.image_dir()),
            max_backdrops: m.max_backdrops,
        }
    }
}

/// A credited person, in the shape `items.metadata.People` stores.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RemotePerson {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Jellyfin `PersonKind`: `Actor`, `Director`, `Writer`, `Producer`, ...
    #[serde(rename = "Type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

/// An image a service offers for an item.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteImage {
    /// Jellyfin `ImageType`: `Primary`, `Backdrop`, `Logo`, `Thumb`, ...
    pub image_type: &'static str,
    pub url: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    /// ISO 639-1 language of any text in the image; `None` for none.
    pub language: Option<String>,
    /// The service's vote average, to rank alternatives.
    pub rating: Option<f64>,
}

/// What a service knows about one item. Empty fields mean "no data".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteMetadata {
    pub name: Option<String>,
    pub original_title: Option<String>,
    pub overview: Option<String>,
    pub tagline: Option<String>,
    pub official_rating: Option<String>,
    pub community_rating: Option<f64>,
    pub production_year: Option<i32>,
    pub premiere_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub run_time_minutes: Option<i32>,
    pub genres: Vec<String>,
    pub studios: Vec<String>,
    pub tags: Vec<String>,
    pub countries: Vec<String>,
    pub people: Vec<RemotePerson>,
    /// `Continuing` or `Ended`, for series.
    pub status: Option<String>,
    pub collection: Option<String>,
    /// Jellyfin provider key (`Tmdb`, `Imdb`, `Tvdb`, `MusicBrainzAlbum`,
    /// ...) to id.
    pub provider_ids: BTreeMap<String, String>,
    pub images: Vec<RemoteImage>,
}

/// Pick the year out of a `YYYY-MM-DD` (or `YYYY`) date string.
pub(crate) fn parse_date(s: Option<&str>) -> Option<NaiveDate> {
    let s = s?.trim();
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

pub(crate) fn parse_year(s: Option<&str>) -> Option<i32> {
    let s = s?.trim();
    s.get(..4)?.parse().ok().filter(|y| *y > 1800)
}

/// Empty strings as `None`.
pub(crate) fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Compare titles loosely: case, punctuation and accents ignored.
#[must_use]
pub fn normalise_title(s: &str) -> String {
    s.chars()
        .filter_map(|c| {
            if c.is_alphanumeric() {
                Some(c.to_lowercase().next().unwrap_or(c))
            } else if c == '&' {
                None
            } else {
                Some(' ')
            }
        })
        .collect::<String>()
        .split_whitespace()
        .filter(|w| *w != "and" && *w != "the" && *w != "a")
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_compare_loosely() {
        assert_eq!(
            normalise_title("The Lord of the Rings: The Two Towers"),
            "lord of rings two towers"
        );
        assert_eq!(
            normalise_title("Law & Order"),
            normalise_title("Law and Order")
        );
        assert_eq!(normalise_title("  WALL·E "), "wall e");
    }

    #[test]
    fn tmdb_read_token_wins_over_api_key() {
        let http = http::Http::new().unwrap();
        let mut config = Config::default();
        assert!(Providers::with_http(&config, http.clone()).tmdb.is_none());
        config.metadata.tmdb_api_key = Some(Secret::new("v3key"));
        let p = Providers::with_http(&config, http.clone());
        assert!(!p.tmdb.unwrap().bearer);
        config.metadata.tmdb_read_token = Some(Secret::new("v4token"));
        let p = Providers::with_http(&config, http.clone());
        assert!(p.tmdb.unwrap().bearer);
        config.metadata.tmdb_read_token = Some(Secret::new("  "));
        assert!(!Providers::with_http(&config, http).tmdb.unwrap().bearer);
    }

    #[test]
    fn dates_and_years() {
        assert_eq!(parse_year(Some("1999-03-31")), Some(1999));
        assert_eq!(parse_year(Some("")), None);
        assert_eq!(
            parse_date(Some("1999-03-31")),
            NaiveDate::from_ymd_opt(1999, 3, 31)
        );
        assert_eq!(parse_date(Some("1999")), None);
    }
}
