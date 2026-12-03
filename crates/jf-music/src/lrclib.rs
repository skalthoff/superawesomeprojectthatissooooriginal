//! LRCLIB (<https://lrclib.net>): free, keyless synced lyrics by artist,
//! title, album and duration.

use std::time::Duration;

use serde::Deserialize;

/// A lyrics record from LRCLIB.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub id: i64,
    #[serde(default)]
    pub track_name: Option<String>,
    #[serde(default)]
    pub artist_name: Option<String>,
    #[serde(default)]
    pub album_name: Option<String>,
    /// Seconds.
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub instrumental: bool,
    #[serde(default)]
    pub plain_lyrics: Option<String>,
    #[serde(default)]
    pub synced_lyrics: Option<String>,
}

impl Record {
    /// The best text: synced LRC, else plain.
    #[must_use]
    pub fn content(&self) -> Option<&str> {
        self.synced_lyrics
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(self
                .plain_lyrics
                .as_deref()
                .filter(|s| !s.trim().is_empty()))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("LRCLIB request failed: {0}")]
    Http(#[from] reqwest::Error),
}

/// A LRCLIB client.
#[derive(Debug, Clone)]
pub struct LrcLib {
    http: reqwest::Client,
    base: String,
}

impl LrcLib {
    /// A client for `base` (`https://lrclib.net`, or a test server).
    pub fn new(base: &str) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            // LRCLIB asks clients to name themselves.
            .user_agent(concat!("jellyfin-rs/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
        })
    }

    /// The record for one track, matched by its signature. `None` when
    /// LRCLIB has nothing.
    pub async fn get(
        &self,
        artist: &str,
        title: &str,
        album: Option<&str>,
        seconds: Option<f64>,
    ) -> Result<Option<Record>, Error> {
        let mut q: Vec<(&str, String)> = vec![
            ("artist_name", artist.to_owned()),
            ("track_name", title.to_owned()),
        ];
        if let Some(a) = album {
            q.push(("album_name", a.to_owned()));
        }
        if let Some(s) = seconds {
            q.push(("duration", format!("{}", s.round())));
        }
        let resp = self
            .http
            .get(format!("{}/api/get", self.base))
            .query(&q)
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(resp.error_for_status()?.json().await?))
    }

    /// Records whose artist and title match, best first.
    pub async fn search(&self, artist: &str, title: &str) -> Result<Vec<Record>, Error> {
        Ok(self
            .http
            .get(format!("{}/api/search", self.base))
            .query(&[("artist_name", artist), ("track_name", title)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    /// One record by id.
    pub async fn by_id(&self, id: i64) -> Result<Option<Record>, Error> {
        let resp = self
            .http
            .get(format!("{}/api/get/{id}", self.base))
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(resp.error_for_status()?.json().await?))
    }
}
