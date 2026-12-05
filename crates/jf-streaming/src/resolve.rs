//! Opening a Spotify or Tidal link against the library: what it is, and
//! the library's own copy of it (track, album, artist, or a playlist's
//! tracks).

use std::collections::HashMap;

use jf_core::id::JfId;
use serde::Serialize;
use serde_json::Value;

use crate::matcher::{ExternalTrack, LibraryIndex, Match};
use crate::services::{spotify_track, tidal_tracks};
use crate::{Provider, Result, Streaming};

/// Further pages of an album's or playlist's tracks to read (of 50 or
/// 100 each).
const MAX_EXTRA_PAGES: usize = 20;

/// What a link points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Kind {
    Track,
    Album,
    Artist,
    Playlist,
}

impl Kind {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "track" => Some(Self::Track),
            "album" => Some(Self::Album),
            "artist" => Some(Self::Artist),
            "playlist" => Some(Self::Playlist),
            _ => None,
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Track => "tracks",
            Self::Album => "albums",
            Self::Artist => "artists",
            Self::Playlist => "playlists",
        }
    }
}

/// A parsed service link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRef {
    pub provider: Provider,
    pub kind: Kind,
    pub id: String,
}

/// Read a link as people paste it: `https://open.spotify.com/track/ID?si=..`,
/// `open.spotify.com/intl-de/album/ID`, `spotify:track:ID`,
/// `https://tidal.com/browse/track/ID`, `listen.tidal.com/album/ID`, or
/// this server's own `/link/spotify/track/ID`.
#[must_use]
pub fn parse_link(link: &str) -> Option<LinkRef> {
    let s = link.trim();
    if let Some(rest) = s.strip_prefix("spotify:") {
        let mut it = rest.split(':');
        let kind = Kind::parse(it.next()?)?;
        let id = it.next()?.to_owned();
        return valid(Provider::Spotify, kind, id);
    }
    let no_scheme = s
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let path = no_scheme.split(['?', '#']).next()?;
    let segs: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
    let host = segs.first()?.to_ascii_lowercase();
    let (provider, rest): (Provider, &[&str]) = if host.ends_with("spotify.com") {
        (Provider::Spotify, &segs[1..])
    } else if host.ends_with("tidal.com") {
        (Provider::Tidal, &segs[1..])
    } else {
        let i = segs.iter().position(|x| x.eq_ignore_ascii_case("link"))?;
        let p: Provider = segs.get(i + 1)?.parse().ok()?;
        (p, &segs[i + 2..])
    };
    let rest: Vec<&str> = rest
        .iter()
        .copied()
        .filter(|x| !x.starts_with("intl-") && *x != "browse" && *x != "embed")
        .collect();
    let kind = Kind::parse(&rest.first()?.to_ascii_lowercase())?;
    valid(provider, kind, (*rest.get(1)?).to_owned())
}

fn valid(provider: Provider, kind: Kind, id: String) -> Option<LinkRef> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    ok.then_some(LinkRef { provider, kind, id })
}

/// A track on the service and its library copy.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ResolvedTrack {
    pub title: String,
    pub artist: String,
    pub duration_ms: Option<i64>,
    pub item_id: Option<JfId>,
    pub method: Option<&'static str>,
}

/// What a link resolved to.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Resolved {
    pub provider: &'static str,
    pub kind: Kind,
    pub title: String,
    /// Artist(s), or the playlist's owner.
    pub subtitle: String,
    pub image_url: Option<String>,
    /// The library's copy: the track, album or artist.
    pub item_id: Option<JfId>,
    /// An album's or playlist's tracks.
    pub tracks: Vec<ResolvedTrack>,
    /// Something the viewer should know (a playlist the service won't
    /// list the tracks of).
    pub note: Option<String>,
}

impl Streaming {
    /// Look a link up on its service and find it in the library. `viewer`
    /// reads with their own account when linked (needed for their own
    /// Spotify playlists).
    pub async fn resolve(
        &self,
        link: &LinkRef,
        viewer: Option<JfId>,
        index: &LibraryIndex,
    ) -> Result<Resolved> {
        let p = link.provider;
        let path = match p {
            Provider::Spotify => format!("/{}/{}", link.kind.path(), link.id),
            Provider::Tidal => {
                let include = match link.kind {
                    Kind::Track => "artists,albums",
                    Kind::Album => "artists,items,coverArt",
                    Kind::Artist => "profileArt",
                    Kind::Playlist => "items,coverArt",
                };
                format!(
                    "/{}/{}?countryCode=US&include={include}",
                    link.kind.path(),
                    link.id
                )
            }
        };
        let v = self.catalog(p, viewer, &path).await?;
        let mut r = Resolved {
            provider: p.key(),
            kind: link.kind,
            title: String::new(),
            subtitle: String::new(),
            image_url: None,
            item_id: None,
            tracks: Vec::new(),
            note: None,
        };
        let mut tracks: Vec<ExternalTrack> = Vec::new();
        let mut upc = None;
        match (p, link.kind) {
            (Provider::Spotify, Kind::Track) => {
                if let Some(t) = spotify_track(&v) {
                    r.title.clone_from(&t.title);
                    r.subtitle = t.artists.join(", ");
                    r.image_url = image(&v["album"]["images"]);
                    tracks.push(t);
                }
            }
            (Provider::Spotify, Kind::Album) => {
                r.title = text(&v["name"]);
                r.subtitle = names(&v["artists"]);
                r.image_url = image(&v["images"]);
                upc = v["external_ids"]["upc"].as_str().map(str::to_owned);
                let album = r.title.clone();
                tracks = v["tracks"]["items"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(spotify_track)
                            .map(|mut t| {
                                t.album = Some(album.clone());
                                t
                            })
                            .collect()
                    })
                    .unwrap_or_default();
            }
            (Provider::Spotify, Kind::Artist) => {
                r.title = text(&v["name"]);
                r.image_url = image(&v["images"]);
            }
            (Provider::Spotify, Kind::Playlist) => {
                r.title = text(&v["name"]);
                r.subtitle = text(&v["owner"]["display_name"]);
                r.image_url = image(&v["images"]);
                // 2026 shape (`items.items[].item`), then the older one.
                let list = v["items"]["items"]
                    .as_array()
                    .or_else(|| v["tracks"]["items"].as_array());
                tracks = list
                    .map(|a| {
                        a.iter()
                            .filter_map(|i| {
                                spotify_track(if i["item"].is_object() {
                                    &i["item"]
                                } else {
                                    &i["track"]
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if tracks.is_empty() {
                    r.note = Some(
                        "Spotify only lists a playlist's songs to its owner. Link your Spotify \
                         account, or copy the playlist into one of your own, to see it here."
                            .into(),
                    );
                }
            }
            (Provider::Tidal, kind) => {
                let d = &v["data"];
                let a = &d["attributes"];
                r.title = a["title"]
                    .as_str()
                    .or_else(|| a["name"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                let included = v["included"].as_array().cloned().unwrap_or_default();
                r.subtitle = included
                    .iter()
                    .filter(|x| x["type"] == "artists")
                    .filter_map(|x| x["attributes"]["name"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                r.image_url = included
                    .iter()
                    .find(|x| x["type"] == "artworks")
                    .and_then(|x| x["attributes"]["files"][0]["href"].as_str())
                    .map(str::to_owned);
                upc = a["barcodeId"].as_str().map(str::to_owned);
                tracks = match kind {
                    Kind::Track => {
                        let mut doc = v.clone();
                        doc["data"] = Value::Array(vec![d.clone()]);
                        tidal_tracks(&doc)
                    }
                    Kind::Album | Kind::Playlist => tidal_tracks(&serde_json::json!({
                        "data": [], "included": included
                    })),
                    Kind::Artist => Vec::new(),
                };
                if kind == Kind::Album {
                    let artist: Vec<String> = r.subtitle.split(", ").map(str::to_owned).collect();
                    for t in &mut tracks {
                        if t.artists.is_empty() {
                            t.artists.clone_from(&artist);
                        }
                        t.album = Some(r.title.clone());
                    }
                }
            }
        }

        // Spotify embeds the first page of an album's or playlist's
        // tracks; follow `next` for the rest, within reason.
        if p == Provider::Spotify && matches!(link.kind, Kind::Album | Kind::Playlist) {
            let page = if link.kind == Kind::Album {
                &v["tracks"]
            } else if v["items"].is_object() {
                &v["items"]
            } else {
                &v["tracks"]
            };
            let mut next = page["next"].as_str().map(str::to_owned);
            let mut pages = 0;
            while let Some(url) = next.take() {
                pages += 1;
                if pages > MAX_EXTRA_PAGES {
                    r.note = Some(format!("Showing the first {} songs.", tracks.len()));
                    break;
                }
                let more = self.catalog(p, viewer, &url).await?;
                if let Some(items) = more["items"].as_array() {
                    for i in items {
                        let t = if i["item"].is_object() {
                            &i["item"]
                        } else if i["track"].is_object() {
                            &i["track"]
                        } else {
                            i
                        };
                        if let Some(mut t) = spotify_track(t) {
                            if link.kind == Kind::Album {
                                t.album = Some(r.title.clone());
                            }
                            tracks.push(t);
                        }
                    }
                }
                next = more["next"].as_str().map(str::to_owned);
            }
        }

        // Match the tracks (stored for reuse).
        let matches = self.match_tracks(p, index, &tracks).await?;
        r.tracks = tracks
            .iter()
            .zip(&matches)
            .map(|(t, m)| ResolvedTrack {
                title: t.title.clone(),
                artist: t.artists.join(", "),
                duration_ms: t.duration_ms,
                item_id: m.map(|m| m.item),
                method: m.map(|m| m.method.key()),
            })
            .collect();
        let db = &self.inner.db;
        r.item_id = match link.kind {
            Kind::Track => matches.first().copied().flatten().map(|m| m.item),
            Kind::Album => {
                let by_upc = match &upc {
                    Some(u) => db.items_by_external("Barcode", u, "MusicAlbum").await?,
                    None => Vec::new(),
                };
                match by_upc.first() {
                    Some(a) => Some(*a),
                    None => self.album_by_tracks(&matches).await?,
                }
            }
            Kind::Artist => db
                .music_artists_by_name(std::slice::from_ref(&r.title))
                .await?
                .get(&r.title.to_lowercase())
                .copied(),
            Kind::Playlist => None,
        };
        if link.kind == Kind::Artist {
            r.tracks.clear();
        }
        Ok(r)
    }

    /// The library album most of an album's matched tracks are on, when
    /// at least half of them are.
    async fn album_by_tracks(&self, matches: &[Option<Match>]) -> Result<Option<JfId>> {
        let items: Vec<JfId> = matches.iter().flatten().map(|m| m.item).collect();
        if items.is_empty() {
            return Ok(None);
        }
        let albums = self.inner.db.albums_of(&items).await?;
        let mut counts: HashMap<JfId, usize> = HashMap::new();
        for a in albums.values() {
            *counts.entry(*a).or_default() += 1;
        }
        Ok(counts
            .into_iter()
            .max_by_key(|(_, n)| *n)
            .filter(|(_, n)| n * 2 >= matches.len())
            .map(|(a, _)| a))
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn names(v: &Value) -> String {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x["name"].as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

/// The largest image in a Spotify `images` list.
fn image(v: &Value) -> Option<String> {
    v.as_array()?
        .iter()
        .max_by_key(|i| i["width"].as_i64().unwrap_or(0))
        .and_then(|i| i["url"].as_str())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_links_as_pasted() {
        let l = parse_link("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=abc").unwrap();
        assert_eq!(
            (l.provider, l.kind, l.id.as_str()),
            (Provider::Spotify, Kind::Track, "4uLU6hMCjMI75M1A2tKUQC")
        );
        let l = parse_link("open.spotify.com/intl-de/album/1DFixLWuPkv3KT3TnV35m3").unwrap();
        assert_eq!(l.kind, Kind::Album);
        let l = parse_link("spotify:playlist:37i9dQZF1DXcBWIGoYBM5M").unwrap();
        assert_eq!(l.kind, Kind::Playlist);
        let l = parse_link("https://tidal.com/browse/track/77646169").unwrap();
        assert_eq!((l.provider, l.id.as_str()), (Provider::Tidal, "77646169"));
        let l = parse_link("https://listen.tidal.com/album/77646168").unwrap();
        assert_eq!(l.kind, Kind::Album);
        let l = parse_link("https://jf.example.com/link/spotify/artist/0OdUWJ0sBjDrqHygGUXeCF")
            .unwrap();
        assert_eq!((l.provider, l.kind), (Provider::Spotify, Kind::Artist));
        assert!(parse_link("https://example.com/track/x").is_none());
        assert!(parse_link("https://open.spotify.com/show/abc").is_none());
        assert!(parse_link("https://open.spotify.com/track/../../etc").is_none());
    }
}
