//! A listener's taste as their Spotify and Tidal accounts describe it,
//! mapped onto the library, for seeding recommendations.
//!
//! Spotify: top tracks and artists (4 weeks, 6 months, all time), the
//! last 50 plays, saved tracks and followed artists. Tidal: the
//! collection's tracks and artists (its API has no top items or history).
//! Read back with [`signals`]; refreshed by the likes sync task.

use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use jf_db::Db;
use reqwest::Method;
use serde_json::Value;

use crate::matcher::{ExternalTrack, LibraryIndex};
use crate::services::spotify_track;
use crate::{Provider, Result, Streaming, StreamingError};

pub use jf_db::TasteRow as TasteSignal;

/// Saved tracks taken as taste, newest first.
const MAX_SAVED: usize = 2_000;

/// Every stored taste signal for a user, from all linked accounts:
/// matched (`item_id` set) and not. Kinds: `top_tracks_short|medium|long`,
/// `top_artists_short|medium|long`, `recent`, `saved`, `followed_artist`,
/// `collection_track`, `collection_artist`. Artist signals carry the
/// artist's name in `title` and a library `MusicArtist` id when found.
pub async fn signals(db: &Db, user: JfId) -> Result<Vec<TasteSignal>> {
    Ok(db.taste_signals(user).await?)
}

enum Item {
    Track(ExternalTrack, Option<DateTime<Utc>>),
    Artist { id: String, name: String },
}

impl Streaming {
    /// Read one account's taste from the service, match it to the
    /// library and store it (replacing the last refresh). Kinds the
    /// service refuses are skipped.
    pub async fn refresh_taste(
        &self,
        user: JfId,
        p: Provider,
        index: &LibraryIndex,
    ) -> Result<usize> {
        let mut lists: Vec<(String, Vec<Item>)> = Vec::new();
        match p {
            Provider::Spotify => {
                for term in ["short", "medium", "long"] {
                    let v = self
                        .soft(self.api(
                            user,
                            p,
                            Method::GET,
                            &format!("/me/top/tracks?time_range={term}_term&limit=50"),
                            None,
                        ))
                        .await?;
                    lists.push((format!("top_tracks_{term}"), tracks_in(&v["items"])));
                    let v = self
                        .soft(self.api(
                            user,
                            p,
                            Method::GET,
                            &format!("/me/top/artists?time_range={term}_term&limit=50"),
                            None,
                        ))
                        .await?;
                    lists.push((format!("top_artists_{term}"), artists_in(&v["items"])));
                }
                let v = self
                    .soft(self.api(
                        user,
                        p,
                        Method::GET,
                        "/me/player/recently-played?limit=50",
                        None,
                    ))
                    .await?;
                let recent = v["items"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|i| {
                                let at = i["played_at"]
                                    .as_str()
                                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                                    .map(|d| d.with_timezone(&Utc));
                                spotify_track(&i["track"]).map(|t| Item::Track(t, at))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                lists.push(("recent".into(), recent));
                let v = self
                    .soft(self.api(
                        user,
                        p,
                        Method::GET,
                        "/me/following?type=artist&limit=50",
                        None,
                    ))
                    .await?;
                lists.push(("followed_artist".into(), artists_in(&v["artists"]["items"])));
                let saved = match self.liked_tracks(user, p).await {
                    Ok(t) => t,
                    Err(e @ (StreamingError::RateLimited { .. } | StreamingError::Relink(_))) => {
                        return Err(e);
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "saved tracks");
                        Vec::new()
                    }
                };
                lists.push((
                    "saved".into(),
                    saved
                        .into_iter()
                        .take(MAX_SAVED)
                        .map(|t| Item::Track(t, None))
                        .collect(),
                ));
            }
            Provider::Tidal => {
                let liked = self.liked_tracks(user, p).await?;
                lists.push((
                    "collection_track".into(),
                    liked
                        .into_iter()
                        .take(MAX_SAVED)
                        .map(|t| Item::Track(t, None))
                        .collect(),
                ));
                let v = self
                    .soft(self.api(
                        user,
                        p,
                        Method::GET,
                        "/userCollectionArtists/me/relationships/items?include=items",
                        None,
                    ))
                    .await?;
                let artists = v["included"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter(|x| x["type"] == "artists")
                            .filter_map(|x| {
                                Some(Item::Artist {
                                    id: x["id"].as_str()?.to_owned(),
                                    name: x["attributes"]["name"].as_str()?.to_owned(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                lists.push(("collection_artist".into(), artists));
            }
        }

        // Match tracks in one go (stored for reuse) and artists by name.
        let tracks: Vec<ExternalTrack> = lists
            .iter()
            .flat_map(|(_, l)| l.iter())
            .filter_map(|i| match i {
                Item::Track(t, _) => Some(t.clone()),
                Item::Artist { .. } => None,
            })
            .collect();
        let mut uniq: Vec<ExternalTrack> = Vec::new();
        for t in tracks {
            if !uniq.iter().any(|u| u.id == t.id) {
                uniq.push(t);
            }
        }
        let matched = self.match_tracks(p, index, &uniq).await?;
        let by_id: std::collections::HashMap<&str, Option<crate::matcher::Match>> =
            uniq.iter().map(|t| t.id.as_str()).zip(matched).collect();
        let names: Vec<String> = lists
            .iter()
            .flat_map(|(_, l)| l.iter())
            .filter_map(|i| match i {
                Item::Artist { name, .. } => Some(name.clone()),
                Item::Track(..) => None,
            })
            .collect();
        let artists = self.inner.db.music_artists_by_name(&names).await?;

        let mut rows = Vec::new();
        for (kind, list) in lists {
            for (rank, item) in list.into_iter().enumerate() {
                #[allow(clippy::cast_possible_wrap)]
                let rank = rank as i64;
                rows.push(match item {
                    Item::Track(t, at) => {
                        let m = by_id.get(t.id.as_str()).copied().flatten();
                        TasteSignal {
                            provider: p.key().into(),
                            kind: kind.clone(),
                            rank,
                            external_id: t.id,
                            isrc: t.isrc,
                            title: t.title,
                            artist: t.artists.join(", "),
                            item_id: m.map(|m| m.item),
                            method: m.map(|m| m.method.key().into()),
                            score: m.map(|m| f64::from(m.score)),
                            at,
                        }
                    }
                    Item::Artist { id, name } => {
                        let found = artists.get(&name.to_lowercase()).copied();
                        TasteSignal {
                            provider: p.key().into(),
                            kind: kind.clone(),
                            rank,
                            external_id: id,
                            isrc: None,
                            artist: name.clone(),
                            title: name,
                            item_id: found,
                            method: found.map(|_| "name".into()),
                            score: found.map(|_| 1.0),
                            at: None,
                        }
                    }
                });
            }
        }
        self.inner
            .db
            .save_taste_signals(user, p.key(), &rows)
            .await?;
        Ok(rows.len())
    }

    /// An optional call: a refusal or odd answer gives `Null`, but rate
    /// limits and dead sign-ins stop the refresh.
    async fn soft(&self, f: impl std::future::Future<Output = Result<Value>>) -> Result<Value> {
        match f.await {
            Ok(v) => Ok(v),
            Err(e @ (StreamingError::RateLimited { .. } | StreamingError::Relink(_))) => Err(e),
            Err(e) => {
                tracing::debug!(error = %e, "taste source skipped");
                Ok(Value::Null)
            }
        }
    }
}

fn tracks_in(v: &Value) -> Vec<Item> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(spotify_track)
                .map(|t| Item::Track(t, None))
                .collect()
        })
        .unwrap_or_default()
}

fn artists_in(v: &Value) -> Vec<Item> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some(Item::Artist {
                        id: x["id"].as_str()?.to_owned(),
                        name: x["name"].as_str()?.to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}
