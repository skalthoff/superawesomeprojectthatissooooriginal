//! The Cover Art Archive: album covers for MusicBrainz releases.

use serde::Deserialize;

use crate::http::{Http, Limit};
use crate::{ProviderError, RemoteImage};

pub const DEFAULT_BASE: &str = "https://coverartarchive.org";

/// A Cover Art Archive client. Cheap to clone.
#[derive(Debug, Clone)]
pub struct CoverArt {
    http: Http,
    base: String,
}

impl CoverArt {
    #[must_use]
    pub fn new(http: Http) -> Self {
        Self {
            http,
            base: DEFAULT_BASE.to_owned(),
        }
    }

    /// Point at another server. For tests.
    #[must_use]
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    /// Front covers for a release, falling back to its release group (any
    /// edition of the same album), as `Primary` images.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn album_art(
        &self,
        release_id: Option<&str>,
        release_group_id: Option<&str>,
    ) -> Result<Vec<RemoteImage>, ProviderError> {
        if let Some(id) = release_id {
            let imgs = self.fetch("release", id).await?;
            if !imgs.is_empty() {
                return Ok(imgs);
            }
        }
        if let Some(id) = release_group_id {
            return self.fetch("release-group", id).await;
        }
        Ok(Vec::new())
    }

    async fn fetch(&self, kind: &str, id: &str) -> Result<Vec<RemoteImage>, ProviderError> {
        if !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            return Ok(Vec::new());
        }
        let url = format!("{}/{kind}/{id}", self.base);
        let r: Option<Listing> = self
            .http
            .get_json(Limit::COVER_ART, |c| c.get(&url))
            .await?;
        let Some(r) = r else {
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let mut images = r.images;
        // The designated front first.
        images.sort_by_key(|i| !i.front);
        for i in images {
            let is_front = i.front || i.types.iter().any(|t| t == "Front");
            if !is_front {
                continue;
            }
            // A 1200px thumbnail is plenty for a cover and far smaller than
            // some original scans.
            let url = i.thumbnails.and_then(|t| t.large_1200).unwrap_or(i.image);
            out.push(RemoteImage {
                image_type: "Primary",
                url: https(&url),
                width: None,
                height: None,
                language: None,
                rating: None,
            });
        }
        Ok(out)
    }
}

/// The archive still lists some URLs as plain http.
fn https(url: &str) -> String {
    url.strip_prefix("http://")
        .map_or_else(|| url.to_owned(), |rest| format!("https://{rest}"))
}

#[derive(Deserialize)]
struct Listing {
    #[serde(default)]
    images: Vec<Image>,
}

#[derive(Deserialize)]
struct Image {
    image: String,
    #[serde(default)]
    front: bool,
    #[serde(default)]
    types: Vec<String>,
    thumbnails: Option<Thumbnails>,
}

#[derive(Deserialize)]
struct Thumbnails {
    #[serde(rename = "1200")]
    large_1200: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrades_http() {
        assert_eq!(
            https("http://coverartarchive.org/x.jpg"),
            "https://coverartarchive.org/x.jpg"
        );
        assert_eq!(https("https://a/b"), "https://a/b");
    }
}
