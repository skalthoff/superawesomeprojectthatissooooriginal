//! Read-only snapshots for the recommendation engine.
//!
//! The engine rebuilds from scratch, so these are plain full-table reads,
//! kept narrow: only the columns it uses, and only the play events that say
//! something about taste.

use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;

use crate::{Db, Result, parse_time};

/// An item as the recommender sees it.
#[derive(Debug, Clone)]
pub struct RecItem {
    pub id: JfId,
    pub kind: ItemKind,
    pub parent_id: Option<JfId>,
    /// For tracks: the album they belong to.
    pub album_id: Option<JfId>,
    pub series_id: Option<JfId>,
    pub library_id: Option<JfId>,
    pub name: String,
    pub production_year: Option<i32>,
    pub community_rating: Option<f64>,
    pub run_time_ticks: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub metadata: serde_json::Value,
}

/// Per-user state for one item.
#[derive(Debug, Clone)]
pub struct RecUserData {
    pub user_id: JfId,
    pub item_id: JfId,
    pub played: bool,
    pub play_count: i64,
    pub last_played_at: Option<DateTime<Utc>>,
    pub is_favorite: bool,
    pub rating: Option<f64>,
}

/// A play-log row.
#[derive(Debug, Clone)]
pub struct RecEvent {
    pub user_id: JfId,
    pub item_id: JfId,
    pub play_session_id: Option<String>,
    /// `start`, `skip`, `stop` or `finish`.
    pub event: String,
    pub position_ticks: Option<i64>,
    pub duration_ticks: Option<i64>,
    pub occurred_at: DateTime<Utc>,
}

fn id(s: Option<String>) -> Option<JfId> {
    s.and_then(|s| s.parse().ok())
}

/// The kinds the recommender builds on.
const KINDS: &str = "('Movie', 'Series', 'Season', 'Episode', 'Trailer', 'MusicAlbum', \
                     'MusicArtist', 'Audio', 'Playlist', 'MusicGenre', 'Genre', 'Folder', \
                     'BoxSet')";

type ItemRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    Option<i64>,
    Option<f64>,
    Option<i64>,
    String,
    Option<serde_json::Value>,
);

impl Db {
    /// Every item worth recommending or recommending from: no extras and no
    /// alternate versions.
    pub async fn rec_items(&self) -> Result<Vec<RecItem>> {
        let rows: Vec<ItemRow> = self
            .json_rows(&format!(
                "SELECT json_group_array(json_array(id, kind, parent_id, album_id, series_id,
                     library_id, name, production_year, community_rating, run_time_ticks,
                     created_at,
                     CASE WHEN json_valid(metadata) THEN json(metadata) END))
                 FROM items
                 WHERE owner_id IS NULL AND primary_version_id IS NULL AND kind IN {KINDS}"
            ))
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some(RecItem {
                    id: r.0.parse().ok()?,
                    kind: r.1.parse().ok()?,
                    parent_id: id(r.2),
                    album_id: id(r.3),
                    series_id: id(r.4),
                    library_id: id(r.5),
                    name: r.6,
                    production_year: r.7.and_then(|y| i32::try_from(y).ok()),
                    community_rating: r.8,
                    run_time_ticks: r.9,
                    created_at: parse_time(&r.10),
                    metadata: r.11.unwrap_or(serde_json::Value::Null),
                })
            })
            .collect())
    }

    /// Outside ids (`MusicBrainzArtist`, `Tmdb`, ...) of every item.
    pub async fn rec_external_ids(&self) -> Result<Vec<(JfId, String, String)>> {
        let rows: Vec<(String, String, String)> = self
            .json_rows(
                "SELECT json_group_array(json_array(item_id, provider, value))
                 FROM item_external_ids",
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(i, p, v)| Some((i.parse().ok()?, p, v)))
            .collect())
    }

    /// Computed embeddings (`item_features` rows named `embedding`), as
    /// little-endian f32 vectors, each passed through `shrink` as it's read.
    ///
    /// Read a page at a time: 157k audio embeddings are 800 MB at full
    /// width, so they're never all held at once.
    pub async fn rec_embeddings(
        &self,
        shrink: impl Fn(Vec<f32>) -> Vec<f32>,
    ) -> Result<Vec<(JfId, Vec<f32>)>> {
        const PAGE: i64 = 2048;
        let mut out = Vec::new();
        let mut after = String::new();
        loop {
            let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
                "SELECT item_id, vector FROM item_features
                 WHERE feature = 'embedding' AND vector IS NOT NULL AND item_id > ?
                 ORDER BY item_id LIMIT ?",
            )
            .bind(&after)
            .bind(PAGE)
            .fetch_all(&self.pool)
            .await?;
            let full = rows.len() as i64 == PAGE;
            if let Some((last, _)) = rows.last() {
                after.clone_from(last);
            }
            out.extend(rows.into_iter().filter_map(|(i, b)| {
                let v: Vec<f32> = b
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes(*c))
                    .collect();
                Some((i.parse().ok()?, shrink(v)))
            }));
            if !full {
                return Ok(out);
            }
        }
    }

    /// Every user's taste signals from linked streaming accounts:
    /// (user, kind, rank, matched item, artist name, match score, at).
    #[allow(clippy::type_complexity)]
    pub async fn rec_streaming_taste(
        &self,
    ) -> Result<
        Vec<(
            JfId,
            String,
            i64,
            Option<JfId>,
            String,
            Option<f64>,
            Option<chrono::DateTime<chrono::Utc>>,
        )>,
    > {
        #[allow(clippy::type_complexity)]
        let rows: Vec<(
            String,
            String,
            i64,
            Option<String>,
            String,
            String,
            Option<f64>,
            Option<String>,
        )> = sqlx::query_as(
            // Only accounts still linked: unlinking leaves the signals
            // behind, but they must stop counting.
            "SELECT s.user_id, s.kind, s.rank, s.item_id, s.title, s.artist, s.score, s.at
               FROM streaming_taste_signals s
               JOIN streaming_accounts a ON a.user_id = s.user_id AND a.provider = s.provider",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(u, kind, rank, item, title, artist, score, at)| {
                // Artist signals carry the artist's name as the title.
                let artist = if kind.contains("artist") {
                    title
                } else {
                    artist
                };
                Some((
                    u.parse().ok()?,
                    kind,
                    rank,
                    item.and_then(|i| i.parse().ok()),
                    artist,
                    score,
                    at.as_deref().map(crate::parse_time),
                ))
            })
            .collect())
    }

    /// Every playlist's entries, in order.
    pub async fn rec_playlist_entries(&self) -> Result<Vec<(JfId, JfId)>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            // Generated mixes are the engine's own output; learning from
            // them would only make it agree with itself.
            "SELECT playlist_id, item_id FROM playlist_items
             WHERE playlist_id NOT IN (SELECT playlist_id FROM generated_playlists)
             ORDER BY playlist_id, position",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(p, i)| Some((p.parse().ok()?, i.parse().ok()?)))
            .collect())
    }

    /// Played state, favourites and ratings that say anything.
    pub async fn rec_user_data(&self) -> Result<Vec<RecUserData>> {
        type Row = (String, String, i64, i64, Option<String>, i64, Option<f64>);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT user_id, item_id, played, play_count, last_played_at, is_favorite, rating
             FROM user_item_data
             WHERE played <> 0 OR play_count > 0 OR is_favorite <> 0 OR rating IS NOT NULL",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some(RecUserData {
                    user_id: r.0.parse().ok()?,
                    item_id: r.1.parse().ok()?,
                    played: r.2 != 0,
                    play_count: r.3,
                    last_played_at: r.4.as_deref().map(parse_time),
                    is_favorite: r.5 != 0,
                    rating: r.6,
                })
            })
            .collect())
    }

    /// Start, skip, stop and finish events: what was played and how far.
    pub async fn rec_events(&self) -> Result<Vec<RecEvent>> {
        type Row = (
            String,
            String,
            Option<String>,
            String,
            Option<i64>,
            Option<i64>,
            String,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT user_id, item_id, play_session_id, event, position_ticks, duration_ticks,
                    occurred_at
             FROM play_events
             WHERE event IN ('start', 'skip', 'stop', 'finish')",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some(RecEvent {
                    user_id: r.0.parse().ok()?,
                    item_id: r.1.parse().ok()?,
                    play_session_id: r.2,
                    event: r.3,
                    position_ticks: r.4,
                    duration_ticks: r.5,
                    occurred_at: parse_time(&r.6),
                })
            })
            .collect())
    }

    /// A cheap fingerprint of everything the recommender reads; it changes
    /// whenever a rebuild would give a different model.
    pub async fn rec_fingerprint(&self) -> Result<String> {
        let (a, b, c, d): (String, i64, String, String) = sqlx::query_as(
            "SELECT
                (SELECT COALESCE(MAX(id), 0) FROM play_events)
                    || ':' || (SELECT COUNT(*) FROM item_features WHERE feature = 'embedding')
                    || ':' || (SELECT COALESCE(MAX(fetched_at), '') FROM lb_fetched)
                    || ':' || (SELECT COUNT(*) || COALESCE(MAX(refreshed_at), '')
                               FROM streaming_taste_signals)
                    || ':' || (SELECT COUNT(*) FROM streaming_accounts),
                (SELECT COUNT(*) FROM items),
                (SELECT COALESCE(MAX(updated_at), '') FROM items),
                -- Weighted by rowid so moving a favourite or rating from one
                -- row to another changes the sum, not just the totals.
                (SELECT COUNT(*) || ':' || COALESCE(MAX(last_played_at), '') || ':'
                        || TOTAL(rowid * (play_count * 7 + is_favorite * 13 + played * 3
                                          + COALESCE(rating, -1) * 17 + 1))
                 FROM user_item_data)",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(format!("{a}/{b}/{c}/{d}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn fingerprint_sees_a_favourite_move_between_items() {
        let db = Db::open_in_memory().await.unwrap();
        let u = db
            .create_user("a", None, &json!({}), &json!({}))
            .await
            .unwrap();
        let (a, b) = (JfId::new_random(), JfId::new_random());
        db.set_favorite(u.id, a, true).await.unwrap();
        db.set_favorite(u.id, b, false).await.unwrap();
        let before = db.rec_fingerprint().await.unwrap();
        db.set_favorite(u.id, a, false).await.unwrap();
        db.set_favorite(u.id, b, true).await.unwrap();
        assert_ne!(db.rec_fingerprint().await.unwrap(), before);
    }

    #[tokio::test]
    async fn streaming_taste_reads_artist_names_from_artist_signals() {
        let db = Db::open_in_memory().await.unwrap();
        let u = db
            .create_user("a", None, &json!({}), &json!({}))
            .await
            .unwrap();
        db.save_streaming_account(&crate::StreamingAccount {
            user_id: u.id,
            provider: "spotify".into(),
            external_id: None,
            display_name: None,
            access_token: "t".into(),
            refresh_token: None,
            expires_at: chrono::Utc::now(),
            scopes: String::new(),
            linked_at: chrono::Utc::now(),
        })
        .await
        .unwrap();
        let before = db.rec_fingerprint().await.unwrap();
        let row = |kind: &str, title: &str, artist: &str| crate::TasteRow {
            provider: "spotify".into(),
            kind: kind.into(),
            rank: 0,
            external_id: "x".into(),
            isrc: None,
            title: title.into(),
            artist: artist.into(),
            item_id: None,
            method: None,
            score: Some(0.8),
            at: None,
        };
        db.save_taste_signals(
            u.id,
            "spotify",
            &[
                row("top_tracks_short", "Song", "Band"),
                row("top_artists_long", "Other Band", ""),
            ],
        )
        .await
        .unwrap();
        let mut got: Vec<(String, String)> = db
            .rec_streaming_taste()
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.1, r.4))
            .collect();
        got.sort();
        assert_eq!(
            got,
            vec![
                ("top_artists_long".into(), "Other Band".into()),
                ("top_tracks_short".into(), "Band".into()),
            ]
        );
        assert_ne!(db.rec_fingerprint().await.unwrap(), before);

        // Unlinking stops the signals counting, and the model rebuilds.
        let linked = db.rec_fingerprint().await.unwrap();
        assert!(db.delete_streaming_account(u.id, "spotify").await.unwrap());
        assert!(db.rec_streaming_taste().await.unwrap().is_empty());
        assert_ne!(db.rec_fingerprint().await.unwrap(), linked);
    }

    #[tokio::test]
    async fn embeddings_are_read_in_pages_and_shrunk() {
        let db = Db::open_in_memory().await.unwrap();
        // More than a page, so the paging has to carry on past the first.
        for k in 0..2100u32 {
            let id = JfId::new_random();
            sqlx::query(
                "INSERT INTO items (id, kind, name, sort_name, created_at, updated_at)
                 VALUES (?, 'Audio', 't', 't', '2026-01-01', '2026-01-01')",
            )
            .bind(id.to_string())
            .execute(&db.pool)
            .await
            .unwrap();
            let v: Vec<u8> = [k as f32, 1.0, 2.0]
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect();
            sqlx::query(
                "INSERT INTO item_features (item_id, feature, vector, model, computed_at)
                 VALUES (?, 'embedding', ?, 'm', '2026-01-01')",
            )
            .bind(id.to_string())
            .bind(v)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        let got = db.rec_embeddings(|v| v[..1].to_vec()).await.unwrap();
        assert_eq!(got.len(), 2100);
        let mut firsts: Vec<u32> = got.iter().map(|(_, v)| v[0] as u32).collect();
        firsts.sort_unstable();
        assert_eq!(firsts, (0..2100).collect::<Vec<_>>());
    }
}
