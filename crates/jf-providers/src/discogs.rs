//! Discogs: artist photos and biographies.
//!
//! Discogs only serves image URLs to authenticated requests, so this needs
//! a personal access token (free, from the Discogs developer settings).
//! Without one the client is not built.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::http::{Http, Limit};
use crate::{ProviderError, RemoteImage, RemoteMetadata, non_empty, normalise_title};

pub const DEFAULT_BASE: &str = "https://api.discogs.com";

/// A Discogs client. Cheap to clone.
#[derive(Clone)]
pub struct Discogs {
    http: Http,
    token: String,
    base: String,
}

impl std::fmt::Debug for Discogs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Discogs")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl Discogs {
    #[must_use]
    pub fn new(http: Http, token: impl Into<String>) -> Self {
        Self {
            http,
            token: token.into().trim().to_owned(),
            base: DEFAULT_BASE.to_owned(),
        }
    }

    /// Point at another server. For tests.
    #[must_use]
    pub fn with_base(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Option<T>, ProviderError> {
        let url = format!("{}{path}", self.base);
        let auth = format!("Discogs token={}", self.token);
        self.http
            .get_json(Limit::DISCOGS, |c| {
                c.get(&url)
                    .query(query)
                    .header(reqwest::header::AUTHORIZATION, &auth)
            })
            .await
    }

    /// Find an artist's Discogs id by exact (loose) name.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn search_artist(&self, name: &str) -> Result<Option<u64>, ProviderError> {
        let r: Option<Search> = self
            .get(
                "/database/search",
                &[("q", name), ("type", "artist"), ("per_page", "5")],
            )
            .await?;
        let want = normalise_title(name);
        Ok(r.and_then(|r| {
            r.results
                .into_iter()
                .find(|h| normalise_title(&strip_suffix(&h.title)) == want)
                .map(|h| h.id)
        }))
    }

    /// An artist's biography and photos.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn artist(&self, id: u64) -> Result<Option<RemoteMetadata>, ProviderError> {
        let a: Option<ArtistDetails> = self.get(&format!("/artists/{id}"), &[]).await?;
        Ok(a.map(|a| {
            let mut ids = BTreeMap::new();
            ids.insert("DiscogsArtist".to_owned(), a.id.to_string());
            let mut images = a.images;
            images.sort_by_key(|i| i.r#type.as_deref() != Some("primary"));
            let mut out = Vec::new();
            for (n, i) in images.into_iter().enumerate() {
                let Some(url) = non_empty(Some(i.uri)) else {
                    continue;
                };
                out.push(RemoteImage {
                    // The primary photo as the artist's picture, others as
                    // backdrops.
                    image_type: if n == 0 { "Primary" } else { "Backdrop" },
                    url,
                    width: i.width,
                    height: i.height,
                    language: None,
                    rating: None,
                });
            }
            RemoteMetadata {
                name: non_empty(Some(strip_suffix(&a.name))),
                overview: a
                    .profile
                    .as_deref()
                    .map(strip_markup)
                    .and_then(|s| non_empty(Some(s))),
                provider_ids: ids,
                images: out,
                ..RemoteMetadata::default()
            }
        }))
    }
}

/// Discogs tells same-named artists apart with a number: "Nirvana (2)".
fn strip_suffix(name: &str) -> String {
    let t = name.trim();
    if let Some(open) = t.rfind(" (") {
        let inner = &t[open + 2..];
        if inner.ends_with(')') && inner[..inner.len() - 1].chars().all(|c| c.is_ascii_digit()) {
            return t[..open].to_owned();
        }
    }
    t.to_owned()
}

/// Turn Discogs markup (`[a=Name]`, `[a123]`, `[l=Label]`, `[url=…]text[/url]`,
/// `[b]…[/b]`) into plain text.
fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let tag = &after[..close];
        // Named references keep their name; numeric ones and formatting
        // tags vanish.
        if let Some((_, value)) = tag.split_once('=')
            && matches!(tag.as_bytes().first(), Some(b'a' | b'l' | b'm' | b'r'))
            && !tag.starts_with("url")
        {
            out.push_str(value);
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out.replace("\r\n", "\n").trim().to_owned()
}

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    results: Vec<SearchHit>,
}

#[derive(Deserialize)]
struct SearchHit {
    id: u64,
    title: String,
}

#[derive(Deserialize)]
struct ArtistDetails {
    id: u64,
    name: String,
    profile: Option<String>,
    #[serde(default)]
    images: Vec<Image>,
}

#[derive(Deserialize)]
struct Image {
    r#type: Option<String>,
    uri: String,
    width: Option<i32>,
    height: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_numbered_suffix() {
        assert_eq!(strip_suffix("Nirvana (2)"), "Nirvana");
        assert_eq!(strip_suffix("Sunn O)))"), "Sunn O)))");
        assert_eq!(strip_suffix("Live (Band)"), "Live (Band)");
    }

    #[test]
    fn strips_markup() {
        assert_eq!(
            strip_markup(
                "Formed by [a=Thom Yorke] and [a12345] on [l=Parlophone]. See [url=http://x]site[/url]. [b]Bold[/b]"
            ),
            "Formed by Thom Yorke and  on Parlophone. See site. Bold"
        );
    }
}
