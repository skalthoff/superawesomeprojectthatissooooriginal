//! What each service's API looks like: reading liked tracks, liking and
//! unliking, and finding a track by ISRC or by name.

use jf_core::id::JfId;
use reqwest::Method;
use serde_json::{Value, json};

use crate::matcher::ExternalTrack;
use crate::{Provider, Result, Streaming};

/// Spotify allows 40 URIs per library write.
const SPOTIFY_WRITE_BATCH: usize = 40;
/// Tidal collection writes, per request.
const TIDAL_WRITE_BATCH: usize = 20;
/// Stop paging after this many liked tracks (a runaway `next` loop).
const MAX_LIKES: usize = 20_000;

impl Streaming {
    /// Every track the user has liked on the service, newest first.
    pub async fn liked_tracks(&self, user: JfId, p: Provider) -> Result<Vec<ExternalTrack>> {
        match p {
            Provider::Spotify => self.spotify_liked(user).await,
            Provider::Tidal => self.tidal_liked(user).await,
        }
    }

    /// Like tracks on the service.
    pub async fn like(&self, user: JfId, p: Provider, ids: &[String]) -> Result<()> {
        self.write_likes(user, p, ids, true).await
    }

    /// Unlike tracks on the service.
    pub async fn unlike(&self, user: JfId, p: Provider, ids: &[String]) -> Result<()> {
        self.write_likes(user, p, ids, false).await
    }

    async fn write_likes(&self, user: JfId, p: Provider, ids: &[String], add: bool) -> Result<()> {
        match p {
            Provider::Spotify => {
                for chunk in ids.chunks(SPOTIFY_WRITE_BATCH) {
                    let uris: Vec<String> = chunk
                        .iter()
                        .map(|id| format!("spotify:track:{id}"))
                        .collect();
                    let path =
                        format!("/me/library?uris={}", crate::oauth::encode(&uris.join(",")));
                    let m = if add { Method::PUT } else { Method::DELETE };
                    self.api(user, p, m, &path, None).await?;
                }
            }
            Provider::Tidal => {
                let cc = self.tidal_country(user).await;
                for chunk in ids.chunks(TIDAL_WRITE_BATCH) {
                    let data: Vec<Value> = chunk
                        .iter()
                        .map(|id| json!({"id": id, "type": "tracks"}))
                        .collect();
                    let path =
                        format!("/userCollectionTracks/me/relationships/items?countryCode={cc}");
                    let m = if add { Method::POST } else { Method::DELETE };
                    self.api(user, p, m, &path, Some(&json!({ "data": data })))
                        .await?;
                }
            }
        }
        Ok(())
    }

    /// Find a library track on the service: by ISRC, else by title and
    /// artist, confirmed with the same rules as matching the other way.
    pub async fn find_track(
        &self,
        user: JfId,
        p: Provider,
        want: &ExternalTrack,
    ) -> Result<Option<String>> {
        let mut found = Vec::new();
        if let Some(isrc) = &want.isrc {
            found = self.search(user, p, SearchBy::Isrc(isrc)).await?;
            if let Some(t) = found.first() {
                return Ok(Some(t.id.clone()));
            }
        }
        if found.is_empty() && !want.title.is_empty() {
            let artist = want.artists.first().cloned().unwrap_or_default();
            found = self
                .search(user, p, SearchBy::Name(&want.title, &artist))
                .await?;
        }
        // Check each hit as the matcher would check a library track.
        Ok(found
            .into_iter()
            .find(|t| crate::matcher::same_track(want, t))
            .map(|t| t.id))
    }

    async fn search(
        &self,
        user: JfId,
        p: Provider,
        by: SearchBy<'_>,
    ) -> Result<Vec<ExternalTrack>> {
        match p {
            Provider::Spotify => {
                let q = match by {
                    SearchBy::Isrc(i) => format!("isrc:{i}"),
                    SearchBy::Name(t, a) => format!("track:{t} artist:{a}"),
                };
                let v = self
                    .catalog(
                        p,
                        Some(user),
                        &format!("/search?type=track&limit=10&q={}", crate::oauth::encode(&q)),
                    )
                    .await?;
                Ok(v["tracks"]["items"]
                    .as_array()
                    .map(|a| a.iter().filter_map(spotify_track).collect())
                    .unwrap_or_default())
            }
            Provider::Tidal => {
                let cc = self.tidal_country(user).await;
                let path = match by {
                    SearchBy::Isrc(i) => format!(
                        "/tracks?countryCode={cc}&filter%5Bisrc%5D={}&include=artists,albums",
                        crate::oauth::encode(i)
                    ),
                    SearchBy::Name(t, a) => format!(
                        "/searchResults/{}/relationships/tracks?countryCode={cc}&include=tracks",
                        crate::oauth::encode(&format!("{t} {a}"))
                    ),
                };
                let v = self.catalog(p, Some(user), &path).await?;
                let mut tracks = tidal_tracks(&v);
                // Search results list ids; the tracks come as `included`
                // without artists. Fetch them whole to compare.
                if tracks.iter().all(|t| t.artists.is_empty()) && !tracks.is_empty() {
                    let ids: Vec<String> = tracks.iter().take(10).map(|t| t.id.clone()).collect();
                    tracks = self.tidal_tracks_by_id(user, &ids).await?;
                }
                Ok(tracks)
            }
        }
    }

    async fn spotify_liked(&self, user: JfId) -> Result<Vec<ExternalTrack>> {
        let mut out = Vec::new();
        let mut next = Some("/me/tracks?limit=50".to_owned());
        while let Some(url) = next.take() {
            let v = self
                .api(user, Provider::Spotify, Method::GET, &url, None)
                .await?;
            if let Some(items) = v["items"].as_array() {
                out.extend(items.iter().filter_map(|i| spotify_track(&i["track"])));
            }
            next = v["next"].as_str().map(str::to_owned);
            if next.is_some() && out.len() >= MAX_LIKES {
                // A partial list would read as unlikes: don't sync at all.
                return Err(too_many_likes(Provider::Spotify));
            }
        }
        Ok(out)
    }

    async fn tidal_liked(&self, user: JfId) -> Result<Vec<ExternalTrack>> {
        let cc = self.tidal_country(user).await;
        let mut ids = Vec::new();
        let mut next = Some(format!(
            "/userCollectionTracks/me/relationships/items?countryCode={cc}"
        ));
        while let Some(url) = next.take() {
            let v = self
                .api(user, Provider::Tidal, Method::GET, &url, None)
                .await?;
            if let Some(items) = v["data"].as_array() {
                ids.extend(
                    items
                        .iter()
                        .filter_map(|i| i["id"].as_str().map(str::to_owned)),
                );
            }
            next = v["links"]["next"].as_str().map(|n| {
                if n.starts_with("http") {
                    n.to_owned()
                } else {
                    // Relative to the API root, as `/userCollectionTracks/...`.
                    n.trim_start_matches("/v2").to_owned()
                }
            });
            if next.is_some() && ids.len() >= MAX_LIKES {
                return Err(too_many_likes(Provider::Tidal));
            }
        }
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(20) {
            out.extend(self.tidal_tracks_by_id(user, chunk).await?);
        }
        // Liked tracks the catalog no longer lists here are still liked:
        // keep their ids so they don't read as unlikes.
        let found: std::collections::HashSet<String> = out.iter().map(|t| t.id.clone()).collect();
        for id in ids {
            if !found.contains(&id) {
                out.push(ExternalTrack {
                    id,
                    isrc: None,
                    title: String::new(),
                    artists: Vec::new(),
                    album: None,
                    duration_ms: None,
                });
            }
        }
        Ok(out)
    }

    async fn tidal_tracks_by_id(&self, user: JfId, ids: &[String]) -> Result<Vec<ExternalTrack>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let cc = self.tidal_country(user).await;
        let path = format!(
            "/tracks?countryCode={cc}&filter%5Bid%5D={}&include=artists,albums",
            crate::oauth::encode(&ids.join(","))
        );
        let v = self.catalog(Provider::Tidal, Some(user), &path).await?;
        Ok(tidal_tracks(&v))
    }

    /// The Tidal account's country (catalog calls need it).
    async fn tidal_country(&self, user: JfId) -> String {
        self.api(user, Provider::Tidal, Method::GET, "/users/me", None)
            .await
            .ok()
            .and_then(|v| {
                v["data"]["attributes"]["country"]
                    .as_str()
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "US".to_owned())
    }
}

fn too_many_likes(p: Provider) -> crate::StreamingError {
    crate::StreamingError::Service(format!(
        "more than {MAX_LIKES} liked tracks on {}; likes sync skipped",
        p.display_name()
    ))
}

enum SearchBy<'a> {
    Isrc(&'a str),
    Name(&'a str, &'a str),
}

/// A Spotify track object.
pub(crate) fn spotify_track(t: &Value) -> Option<ExternalTrack> {
    let id = t["id"].as_str()?;
    Some(ExternalTrack {
        id: id.to_owned(),
        isrc: t["external_ids"]["isrc"].as_str().map(str::to_owned),
        title: t["name"].as_str().unwrap_or_default().to_owned(),
        artists: t["artists"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        album: t["album"]["name"].as_str().map(str::to_owned),
        duration_ms: t["duration_ms"].as_i64(),
    })
}

/// Tracks in a Tidal JSON:API document: `data` (or `included`) tracks,
/// with artist and album names from `included`.
pub(crate) fn tidal_tracks(doc: &Value) -> Vec<ExternalTrack> {
    let included = doc["included"].as_array().cloned().unwrap_or_default();
    let name_of = |kind: &str, id: &str, field: &str| -> Option<String> {
        included
            .iter()
            .find(|x| x["type"] == kind && x["id"] == id)
            .and_then(|x| x["attributes"][field].as_str().map(str::to_owned))
    };
    let mut resources: Vec<&Value> = doc["data"]
        .as_array()
        .map(|a| a.iter().filter(|x| x["type"] == "tracks").collect())
        .unwrap_or_default();
    if resources.iter().all(|r| r["attributes"].is_null()) {
        resources = included.iter().filter(|x| x["type"] == "tracks").collect();
    }
    resources
        .into_iter()
        .filter_map(|t| {
            let id = t["id"].as_str()?;
            let a = &t["attributes"];
            let rel_ids = |rel: &str| -> Vec<String> {
                t["relationships"][rel]["data"]
                    .as_array()
                    .map(|d| {
                        d.iter()
                            .filter_map(|x| x["id"].as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            Some(ExternalTrack {
                id: id.to_owned(),
                isrc: a["isrc"].as_str().map(str::to_owned),
                title: a["title"].as_str().unwrap_or_default().to_owned(),
                artists: rel_ids("artists")
                    .iter()
                    .filter_map(|i| name_of("artists", i, "name"))
                    .collect(),
                album: rel_ids("albums")
                    .first()
                    .and_then(|i| name_of("albums", i, "title")),
                duration_ms: a["duration"].as_str().and_then(iso_duration_ms),
            })
        })
        .collect()
}

/// `PT3M25S` → 205000.
pub(crate) fn iso_duration_ms(s: &str) -> Option<i64> {
    let rest = s.strip_prefix("PT")?;
    let mut total = 0f64;
    let mut num = String::new();
    for c in rest.chars() {
        match c {
            'H' => total += num.parse::<f64>().ok()? * 3600.0,
            'M' => total += num.parse::<f64>().ok()? * 60.0,
            'S' => total += num.parse::<f64>().ok()?,
            _ => {
                num.push(c);
                continue;
            }
        }
        num.clear();
    }
    #[allow(clippy::cast_possible_truncation)]
    Some((total * 1000.0).round() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_durations() {
        assert_eq!(iso_duration_ms("PT3M25S"), Some(205_000));
        assert_eq!(iso_duration_ms("PT1H2M3.5S"), Some(3_723_500));
        assert_eq!(iso_duration_ms("3:25"), None);
    }

    #[test]
    fn reads_spotify_and_tidal_tracks() {
        let s = spotify_track(&json!({
            "id": "abc", "name": "Creep", "duration_ms": 238000,
            "external_ids": {"isrc": "GBAYE9200070"},
            "artists": [{"name": "Radiohead"}], "album": {"name": "Pablo Honey"}
        }))
        .unwrap();
        assert_eq!(s.isrc.as_deref(), Some("GBAYE9200070"));
        assert_eq!(s.artists, ["Radiohead"]);

        let doc = json!({
            "data": [{"id": "1", "type": "tracks",
                "attributes": {"title": "Creep", "isrc": "GBAYE9200070", "duration": "PT3M58S"},
                "relationships": {
                    "artists": {"data": [{"id": "9", "type": "artists"}]},
                    "albums": {"data": [{"id": "7", "type": "albums"}]}}}],
            "included": [
                {"id": "9", "type": "artists", "attributes": {"name": "Radiohead"}},
                {"id": "7", "type": "albums", "attributes": {"title": "Pablo Honey"}}]
        });
        let t = &tidal_tracks(&doc)[0];
        assert_eq!(t.artists, ["Radiohead"]);
        assert_eq!(t.album.as_deref(), Some("Pablo Honey"));
        assert_eq!(t.duration_ms, Some(238_000));
    }
}
