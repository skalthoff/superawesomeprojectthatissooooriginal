//! MusicBrainz: albums (releases and release groups) and artists.
//!
//! MusicBrainz allows one request a second, so a lookup by id costs one
//! request and a search two (search, then the release). Albums whose
//! tags carry MusicBrainz ids skip the search.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::http::{Http, Limit};
use crate::{ProviderError, RemoteMetadata, non_empty, normalise_title, parse_date, parse_year};

pub const DEFAULT_BASE: &str = "https://musicbrainz.org/ws/2";

/// Lowest search score (0-100) accepted as a match.
const MIN_SCORE: u8 = 90;
/// Genres kept per item: MusicBrainz lists every tag anyone voted for.
const MAX_GENRES: usize = 8;

/// A MusicBrainz client. Cheap to clone.
#[derive(Debug, Clone)]
pub struct MusicBrainz {
    http: Http,
    base: String,
}

/// An album as MusicBrainz knows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Album {
    pub release_id: String,
    pub release_group_id: Option<String>,
    /// MusicBrainz ids of the album artists.
    pub artist_ids: Vec<String>,
    pub metadata: RemoteMetadata,
}

/// An artist as MusicBrainz knows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Artist {
    pub id: String,
    /// The artist's Discogs id, from MusicBrainz's links.
    pub discogs_id: Option<u64>,
    pub metadata: RemoteMetadata,
}

impl MusicBrainz {
    #[must_use]
    pub fn new(http: Http) -> Self {
        Self {
            http,
            base: DEFAULT_BASE.to_owned(),
        }
    }

    /// Point at another server (a mirror, or a test server).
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
        self.http
            .get_json(Limit::MUSICBRAINZ, |c| {
                c.get(&url)
                    .query(query)
                    .query(&[("fmt", "json")])
                    .header(reqwest::header::ACCEPT, "application/json")
            })
            .await
    }

    /// A release (one edition of an album) by id.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn release(&self, id: &str) -> Result<Option<Album>, ProviderError> {
        let r: Option<Release> = self
            .get(
                &format!("/release/{}", mbid(id)?),
                &[("inc", "artist-credits+labels+release-groups+genres")],
            )
            .await?;
        Ok(r.map(album_from_release))
    }

    /// Find an album by title and album artist. Returns the best release of
    /// a release group scoring at least 90.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn search_release(
        &self,
        album: &str,
        artist: Option<&str>,
    ) -> Result<Option<String>, ProviderError> {
        let mut q = format!("release:\"{}\"", lucene_escape(album));
        if let Some(a) = artist.filter(|a| !a.trim().is_empty()) {
            q.push_str(&format!(" AND artist:\"{}\"", lucene_escape(a)));
        }
        let r: Option<ReleaseSearch> = self
            .get("/release", &[("query", &q), ("limit", "10")])
            .await?;
        let want = normalise_title(album);
        Ok(r.and_then(|r| {
            r.releases
                .into_iter()
                .filter(|h| h.score.unwrap_or(0) >= MIN_SCORE)
                // Prefer an exact title, then an official release.
                .max_by_key(|h| {
                    (
                        normalise_title(h.title.as_deref().unwrap_or("")) == want,
                        h.status.as_deref() == Some("Official"),
                        h.score.unwrap_or(0),
                    )
                })
                .map(|h| h.id)
        }))
    }

    /// An artist by id, with genres and links to other sites.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn artist(&self, id: &str) -> Result<Option<Artist>, ProviderError> {
        let a: Option<ArtistDetails> = self
            .get(
                &format!("/artist/{}", mbid(id)?),
                &[("inc", "genres+url-rels")],
            )
            .await?;
        Ok(a.map(artist_from_details))
    }

    /// Find an artist by name. Only a near-certain match (score 90+ with
    /// the same name) is returned, since names are often shared.
    ///
    /// # Errors
    /// On network or API errors.
    pub async fn search_artist(&self, name: &str) -> Result<Option<String>, ProviderError> {
        let q = format!("artist:\"{}\"", lucene_escape(name));
        let r: Option<ArtistSearch> = self
            .get("/artist", &[("query", &q), ("limit", "5")])
            .await?;
        let want = normalise_title(name);
        Ok(r.and_then(|r| {
            r.artists
                .into_iter()
                .filter(|h| h.score.unwrap_or(0) >= MIN_SCORE)
                .find(|h| {
                    normalise_title(&h.name) == want
                        || h.sort_name
                            .as_deref()
                            .is_some_and(|s| normalise_title(s) == want)
                })
                .map(|h| h.id)
        }))
    }
}

/// Reject anything that isn't a MusicBrainz id before it goes in a URL.
fn mbid(id: &str) -> Result<&str, ProviderError> {
    let id = id.trim();
    let ok = id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if ok {
        Ok(id)
    } else {
        Err(ProviderError::Status {
            status: 400,
            url: format!("invalid MusicBrainz id {id:?}"),
        })
    }
}

/// Escape Lucene query syntax characters.
fn lucene_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "+-&|!(){}[]^\"~*?:\\/".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn top_genres(mut genres: Vec<Genre>) -> Vec<String> {
    genres.sort_by_key(|g| std::cmp::Reverse(g.count.unwrap_or(0)));
    genres
        .into_iter()
        .filter_map(|g| non_empty(Some(g.name)))
        .map(|g| title_case(&g))
        .take(MAX_GENRES)
        .collect()
}

/// MusicBrainz genres are lower case ("hip hop"); show them as titles.
fn title_case(s: &str) -> String {
    s.split(' ')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn album_from_release(r: Release) -> Album {
    let mut ids = BTreeMap::new();
    ids.insert("MusicBrainzAlbum".to_owned(), r.id.clone());
    let artist_ids: Vec<String> = r
        .artist_credit
        .iter()
        .map(|c| c.artist.id.clone())
        .collect();
    if let Some(first) = artist_ids.first() {
        ids.insert("MusicBrainzAlbumArtist".to_owned(), first.clone());
    }
    let rg = r.release_group;
    let rg_id = rg.as_ref().map(|g| g.id.clone());
    if let Some(id) = &rg_id {
        ids.insert("MusicBrainzReleaseGroup".to_owned(), id.clone());
    }
    // The first release date of the album, not of this edition.
    let date = rg
        .as_ref()
        .and_then(|g| g.first_release_date.clone())
        .or(r.date);
    let mut genres = top_genres(r.genres);
    if genres.is_empty() {
        genres = rg.map(|g| top_genres(g.genres)).unwrap_or_default();
    }
    let studios = r
        .label_info
        .into_iter()
        .filter_map(|l| l.label.and_then(|l| non_empty(l.name)))
        .fold(Vec::new(), |mut v, l| {
            if !v.contains(&l) {
                v.push(l);
            }
            v
        });
    Album {
        release_id: r.id,
        release_group_id: rg_id,
        artist_ids,
        metadata: RemoteMetadata {
            name: non_empty(Some(r.title)),
            production_year: parse_year(date.as_deref()),
            premiere_date: parse_date(date.as_deref()),
            genres,
            studios,
            countries: r.country.into_iter().collect(),
            provider_ids: ids,
            ..RemoteMetadata::default()
        },
    }
}

fn artist_from_details(a: ArtistDetails) -> Artist {
    let mut ids = BTreeMap::new();
    ids.insert("MusicBrainzArtist".to_owned(), a.id.clone());
    let discogs_id: Option<u64> = a.relations.iter().find_map(|r| {
        let url = &r.url.as_ref()?.resource;
        let rest = url.split("discogs.com/artist/").nth(1)?;
        rest.split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    });
    if let Some(d) = discogs_id {
        ids.insert("DiscogsArtist".to_owned(), d.to_string());
    }
    let span = a.life_span.unwrap_or_default();
    Artist {
        id: a.id,
        discogs_id,
        metadata: RemoteMetadata {
            name: non_empty(Some(a.name)),
            premiere_date: parse_date(span.begin.as_deref()),
            production_year: parse_year(span.begin.as_deref()),
            end_date: parse_date(span.end.as_deref()),
            genres: top_genres(a.genres),
            countries: a.country.into_iter().collect(),
            provider_ids: ids,
            ..RemoteMetadata::default()
        },
    }
}

// ---- Wire types ----

#[derive(Deserialize)]
struct Genre {
    name: String,
    count: Option<u32>,
}

#[derive(Deserialize)]
struct ArtistRef {
    id: String,
}

#[derive(Deserialize)]
struct ArtistCredit {
    artist: ArtistRef,
}

#[derive(Deserialize)]
struct ReleaseGroup {
    id: String,
    #[serde(rename = "first-release-date")]
    first_release_date: Option<String>,
    #[serde(default)]
    genres: Vec<Genre>,
}

#[derive(Deserialize)]
struct Label {
    name: Option<String>,
}

#[derive(Deserialize)]
struct LabelInfo {
    label: Option<Label>,
}

#[derive(Deserialize)]
struct Release {
    id: String,
    title: String,
    date: Option<String>,
    country: Option<String>,
    #[serde(rename = "artist-credit", default)]
    artist_credit: Vec<ArtistCredit>,
    #[serde(rename = "release-group")]
    release_group: Option<ReleaseGroup>,
    #[serde(rename = "label-info", default)]
    label_info: Vec<LabelInfo>,
    #[serde(default)]
    genres: Vec<Genre>,
}

#[derive(Deserialize)]
struct ReleaseSearch {
    #[serde(default)]
    releases: Vec<ReleaseHit>,
}

#[derive(Deserialize)]
struct ReleaseHit {
    id: String,
    score: Option<u8>,
    title: Option<String>,
    status: Option<String>,
}

#[derive(Deserialize)]
struct ArtistSearch {
    #[serde(default)]
    artists: Vec<ArtistHit>,
}

#[derive(Deserialize)]
struct ArtistHit {
    id: String,
    name: String,
    #[serde(rename = "sort-name")]
    sort_name: Option<String>,
    score: Option<u8>,
}

#[derive(Deserialize, Default)]
struct LifeSpan {
    begin: Option<String>,
    end: Option<String>,
}

#[derive(Deserialize)]
struct UrlRef {
    resource: String,
}

#[derive(Deserialize)]
struct Relation {
    url: Option<UrlRef>,
}

#[derive(Deserialize)]
struct ArtistDetails {
    id: String,
    name: String,
    country: Option<String>,
    #[serde(rename = "life-span")]
    life_span: Option<LifeSpan>,
    #[serde(default)]
    genres: Vec<Genre>,
    #[serde(default)]
    relations: Vec<Relation>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_lucene() {
        assert_eq!(lucene_escape("AC/DC: Live!"), "AC\\/DC\\: Live\\!");
    }

    #[test]
    fn validates_ids() {
        assert!(mbid("5b11f4ce-a62d-471e-81fc-a69a8278c7da").is_ok());
        assert!(mbid("../../etc").is_err());
    }

    #[test]
    fn parses_a_release() {
        let json = r#"{
            "id": "b84ee12a-09ef-421b-82de-0441a926375b",
            "title": "OK Computer",
            "date": "1997-05-21",
            "country": "GB",
            "artist-credit": [{"name": "Radiohead", "artist": {"id": "a74b1b7f-71a5-4011-9441-d0b5e4122711", "name": "Radiohead"}}],
            "release-group": {"id": "b1392450-e666-3926-a536-22c65f834433", "first-release-date": "1997-05-21",
                              "genres": [{"name": "alternative rock", "count": 12}]},
            "label-info": [{"label": {"name": "Parlophone"}}, {"label": {"name": "Parlophone"}}],
            "genres": []
        }"#;
        let album = album_from_release(serde_json::from_str(json).unwrap());
        assert_eq!(album.metadata.name.as_deref(), Some("OK Computer"));
        assert_eq!(album.metadata.production_year, Some(1997));
        assert_eq!(album.metadata.genres, vec!["Alternative Rock"]);
        assert_eq!(album.metadata.studios, vec!["Parlophone"]);
        assert_eq!(
            album
                .metadata
                .provider_ids
                .get("MusicBrainzReleaseGroup")
                .map(String::as_str),
            Some("b1392450-e666-3926-a536-22c65f834433")
        );
        assert_eq!(
            album.artist_ids,
            vec!["a74b1b7f-71a5-4011-9441-d0b5e4122711"]
        );
    }

    #[test]
    fn finds_discogs_link() {
        let json = r#"{
            "id": "a74b1b7f-71a5-4011-9441-d0b5e4122711", "name": "Radiohead", "country": "GB",
            "life-span": {"begin": "1991", "end": null},
            "genres": [{"name": "art rock", "count": 5}, {"name": "rock", "count": 9}],
            "relations": [{"type": "discogs", "url": {"resource": "https://www.discogs.com/artist/3840-Radiohead"}}]
        }"#;
        let a = artist_from_details(serde_json::from_str(json).unwrap());
        assert_eq!(a.discogs_id, Some(3840));
        assert_eq!(a.metadata.genres, vec!["Rock", "Art Rock"]);
        assert_eq!(a.metadata.production_year, Some(1991));
    }
}
