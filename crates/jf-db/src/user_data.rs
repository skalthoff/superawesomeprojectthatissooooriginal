//! Per-user item state: played, resume position, favourites, ratings, and
//! the counts and "next up" lists built from them.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use sqlx::FromRow;

use crate::{Db, Result, now, parse_time};

/// Ticks (100 ns) per second.
const TICKS_PER_SECOND: i64 = 10_000_000;

/// Upstream's resume rules (`ServerConfiguration` defaults): stopping
/// before 5% starts over, after 90% counts as watched, and items shorter
/// than five minutes never keep a resume point.
pub const MIN_RESUME_PCT: f64 = 5.0;

/// SQL for "a resume point (at least [`MIN_RESUME_PCT`] in) is saved,
/// and this progress report (`?2` item) is before that threshold".
const BRIEF: &str = "user_item_data.playback_position_ticks * 100 >= 5 * (SELECT run_time_ticks FROM items WHERE id = ?2) \
     AND excluded.playback_position_ticks * 100 < 5 * (SELECT run_time_ticks FROM items WHERE id = ?2)";
pub const MAX_RESUME_PCT: f64 = 90.0;
pub const MIN_RESUME_DURATION_SECONDS: i64 = 300;

/// One past watch, for home-row ranking.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchRow {
    pub item: JfId,
    pub series: Option<JfId>,
    pub is_movie: bool,
    pub at: DateTime<Utc>,
}

/// A user's state for one item.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserData {
    pub played: bool,
    pub play_count: i64,
    pub last_played_at: Option<DateTime<Utc>>,
    pub playback_position_ticks: i64,
    pub is_favorite: bool,
    pub rating: Option<f64>,
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_index: Option<i32>,
}

#[derive(FromRow)]
struct UserDataRow {
    item_id: String,
    played: bool,
    play_count: i64,
    last_played_at: Option<String>,
    playback_position_ticks: i64,
    is_favorite: bool,
    rating: Option<f64>,
    audio_stream_index: Option<i64>,
    subtitle_stream_index: Option<i64>,
}

impl From<UserDataRow> for UserData {
    fn from(r: UserDataRow) -> Self {
        Self {
            played: r.played,
            play_count: r.play_count,
            last_played_at: r.last_played_at.as_deref().map(parse_time),
            playback_position_ticks: r.playback_position_ticks,
            is_favorite: r.is_favorite,
            rating: r.rating,
            audio_stream_index: r.audio_stream_index.and_then(|n| i32::try_from(n).ok()),
            subtitle_stream_index: r.subtitle_stream_index.and_then(|n| i32::try_from(n).ok()),
        }
    }
}

/// Episode counts for a series or season, for one user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EpisodeCounts {
    pub total: i64,
    pub unplayed: i64,
    /// The newest last-played time among the episodes.
    pub last_played_at: Option<DateTime<Utc>>,
}

/// What a playback report says happened.
#[derive(Debug, Clone, Copy)]
pub struct PlaybackStop {
    pub position_ticks: Option<i64>,
    pub run_time_ticks: Option<i64>,
}

/// Which items a played/favourite change applies to.
fn playable_under(id: &str) -> (&'static str, Vec<String>) {
    (
        "WITH RECURSIVE tree(id) AS (
             SELECT ?1
             UNION SELECT i.id FROM items i JOIN tree t ON i.parent_id = t.id
         )
         SELECT id FROM items
         WHERE (id IN (SELECT id FROM tree) OR series_id = ?1 OR season_id = ?1
                OR library_id = ?1
                OR id IN (SELECT item_id FROM collection_items WHERE collection_id = ?1))
           AND kind IN ('Movie', 'Episode', 'Video', 'Audio', 'Trailer')
           AND is_virtual = 0",
        vec![id.to_owned()],
    )
}

impl Db {
    /// A user's state for the given items; items without any are left out.
    pub async fn user_data(&self, user: JfId, items: &[JfId]) -> Result<HashMap<JfId, UserData>> {
        let mut out = HashMap::new();
        for chunk in items.chunks(500) {
            let mut q = sqlx::QueryBuilder::new(
                "SELECT item_id, played, play_count, last_played_at, playback_position_ticks,
                        is_favorite, rating, audio_stream_index, subtitle_stream_index
                 FROM user_item_data WHERE user_id = ",
            );
            q.push_bind(user.to_n()).push(" AND item_id IN (");
            let mut sep = q.separated(", ");
            for id in chunk {
                sep.push_bind(id.to_n());
            }
            q.push(")");
            let rows: Vec<UserDataRow> = q.build_query_as().fetch_all(&self.pool).await?;
            for r in rows {
                if let Ok(id) = r.item_id.parse() {
                    out.insert(id, r.into());
                }
            }
        }
        Ok(out)
    }

    /// Episode counts per series (`by_season` false) or season, for one
    /// user, over non-virtual episodes outside the specials season unless
    /// asked for a season directly.
    pub async fn episode_counts(
        &self,
        user: JfId,
        parents: &[JfId],
        by_season: bool,
    ) -> Result<HashMap<JfId, EpisodeCounts>> {
        let col = if by_season { "season_id" } else { "series_id" };
        let mut out = HashMap::new();
        for chunk in parents.chunks(500) {
            let mut q = sqlx::QueryBuilder::new(format!(
                "SELECT i.{col} AS parent, COUNT(*) AS total,
                        SUM(CASE WHEN COALESCE(u.played, 0) = 1 THEN 0 ELSE 1 END) AS unplayed,
                        MAX(u.last_played_at) AS last_played
                 FROM items i
                 LEFT JOIN user_item_data u ON u.item_id = i.id AND u.user_id = "
            ));
            q.push_bind(user.to_n());
            q.push(" WHERE i.kind = 'Episode' AND i.is_virtual = 0");
            q.push(" AND i.primary_version_id IS NULL AND i.owner_id IS NULL");
            if !by_season {
                q.push(" AND COALESCE(i.parent_index_number, 1) != 0");
            }
            q.push(format!(" AND i.{col} IN ("));
            let mut sep = q.separated(", ");
            for id in chunk {
                sep.push_bind(id.to_n());
            }
            q.push(format!(") GROUP BY i.{col}"));
            let rows: Vec<(String, i64, i64, Option<String>)> =
                q.build_query_as().fetch_all(&self.pool).await?;
            for (p, total, unplayed, last) in rows {
                if let Ok(id) = p.parse() {
                    out.insert(
                        id,
                        EpisodeCounts {
                            total,
                            unplayed,
                            last_played_at: last.as_deref().map(parse_time),
                        },
                    );
                }
            }
        }
        Ok(out)
    }

    /// Mark an item played or unplayed. On a series, season or folder this
    /// applies to every playable item below it, as upstream does.
    pub async fn set_played(
        &self,
        user: JfId,
        item: JfId,
        played: bool,
        at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        let (sql, binds) = playable_under(&item.to_n());
        let mut q = sqlx::query_as::<_, (String,)>(sql);
        for b in binds {
            q = q.bind(b);
        }
        let ids: Vec<(String,)> = q.fetch_all(&self.pool).await?;
        let at = at.map_or_else(now, |t| {
            t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
        });
        let mut tx = self.write_tx().await?;
        for (id,) in ids {
            if played {
                sqlx::query(
                    "INSERT INTO user_item_data
                        (user_id, item_id, played, play_count, last_played_at, playback_position_ticks)
                     VALUES (?, ?, 1, 1, ?, 0)
                     ON CONFLICT(user_id, item_id) DO UPDATE SET
                        played = 1,
                        play_count = CASE WHEN user_item_data.played THEN user_item_data.play_count
                                          ELSE user_item_data.play_count + 1 END,
                        last_played_at = excluded.last_played_at,
                        playback_position_ticks = 0",
                )
                .bind(user.to_n())
                .bind(&id)
                .bind(&at)
                .execute(&mut *tx)
                .await?;
            } else {
                sqlx::query(
                    "UPDATE user_item_data SET played = 0, play_count = 0,
                        playback_position_ticks = 0, last_played_at = NULL
                     WHERE user_id = ? AND item_id = ?",
                )
                .bind(user.to_n())
                .bind(&id)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Favourite or unfavourite one item.
    pub async fn set_favorite(&self, user: JfId, item: JfId, favorite: bool) -> Result<()> {
        sqlx::query(
            "INSERT INTO user_item_data (user_id, item_id, is_favorite) VALUES (?, ?, ?)
             ON CONFLICT(user_id, item_id) DO UPDATE SET is_favorite = excluded.is_favorite",
        )
        .bind(user.to_n())
        .bind(item.to_n())
        .bind(favorite)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Rate an item from 0 to 10, or clear the rating.
    pub async fn set_rating(&self, user: JfId, item: JfId, rating: Option<f64>) -> Result<()> {
        sqlx::query(
            "INSERT INTO user_item_data (user_id, item_id, rating) VALUES (?, ?, ?)
             ON CONFLICT(user_id, item_id) DO UPDATE SET rating = excluded.rating",
        )
        .bind(user.to_n())
        .bind(item.to_n())
        .bind(rating.map(|r| r.clamp(0.0, 10.0)))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Write a whole state, as `POST /UserItems/{id}/UserData` does.
    pub async fn put_user_data(&self, user: JfId, item: JfId, d: &UserData) -> Result<()> {
        sqlx::query(
            "INSERT INTO user_item_data
                (user_id, item_id, played, play_count, last_played_at, playback_position_ticks,
                 is_favorite, rating, audio_stream_index, subtitle_stream_index)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(user_id, item_id) DO UPDATE SET
                played = excluded.played, play_count = excluded.play_count,
                last_played_at = excluded.last_played_at,
                playback_position_ticks = excluded.playback_position_ticks,
                is_favorite = excluded.is_favorite, rating = excluded.rating,
                audio_stream_index = excluded.audio_stream_index,
                subtitle_stream_index = excluded.subtitle_stream_index",
        )
        .bind(user.to_n())
        .bind(item.to_n())
        .bind(d.played)
        .bind(d.play_count)
        .bind(
            d.last_played_at
                .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)),
        )
        .bind(d.playback_position_ticks)
        .bind(d.is_favorite)
        .bind(d.rating)
        .bind(d.audio_stream_index)
        .bind(d.subtitle_stream_index)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Save a resume position while playing.
    pub async fn set_progress(&self, user: JfId, item: JfId, position_ticks: i64) -> Result<()> {
        // A play that hasn't got past the start (skipping through a season
        // on the way to another episode) leaves a saved position alone.
        sqlx::query(&format!(
            "INSERT INTO user_item_data (user_id, item_id, playback_position_ticks, last_played_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(user_id, item_id) DO UPDATE SET
                playback_position_ticks = CASE WHEN {BRIEF} THEN playback_position_ticks
                    ELSE excluded.playback_position_ticks END,
                last_played_at = CASE WHEN {BRIEF} THEN last_played_at
                    ELSE excluded.last_played_at END"
        ))
        .bind(user.to_n())
        .bind(item.to_n())
        .bind(position_ticks.max(0))
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A playback started: count it, as upstream does on every start.
    pub async fn playback_started(&self, user: JfId, item: JfId) -> Result<()> {
        sqlx::query(
            "INSERT INTO user_item_data (user_id, item_id, play_count, last_played_at)
             VALUES (?, ?, 1, ?)
             ON CONFLICT(user_id, item_id) DO UPDATE SET
                play_count = play_count + 1,
                last_played_at = excluded.last_played_at",
        )
        .bind(user.to_n())
        .bind(item.to_n())
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Remember the audio and subtitle tracks a user is playing an item
    /// with (`None` leaves a pick as it is, `Some(None)` forgets it), as
    /// upstream does on every progress report.
    pub async fn set_track_picks(
        &self,
        user: JfId,
        item: JfId,
        audio: Option<Option<i32>>,
        subtitle: Option<Option<i32>>,
    ) -> Result<()> {
        if audio.is_none() && subtitle.is_none() {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO user_item_data (user_id, item_id, audio_stream_index, subtitle_stream_index)
             VALUES (?1, ?2, ?4, ?6)
             ON CONFLICT(user_id, item_id) DO UPDATE SET
                audio_stream_index = CASE WHEN ?3 THEN ?4 ELSE audio_stream_index END,
                subtitle_stream_index = CASE WHEN ?5 THEN ?6 ELSE subtitle_stream_index END
             WHERE (?3 AND audio_stream_index IS NOT ?4)
                OR (?5 AND subtitle_stream_index IS NOT ?6)",
        )
        .bind(user.to_n())
        .bind(item.to_n())
        .bind(audio.is_some())
        .bind(audio.flatten())
        .bind(subtitle.is_some())
        .bind(subtitle.flatten())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Apply a playback stop with upstream's resume rules. Returns whether
    /// the item now counts as played.
    pub async fn playback_stopped(&self, user: JfId, item: JfId, s: PlaybackStop) -> Result<bool> {
        let current = self
            .user_data(user, &[item])
            .await?
            .remove(&item)
            .unwrap_or_default();
        let mut d = current.clone();
        let played = match (s.position_ticks, s.run_time_ticks) {
            (Some(pos), Some(rt)) if rt > 0 => {
                let pct = pos as f64 * 100.0 / rt as f64;
                let saved_pct = current.playback_position_ticks as f64 * 100.0 / rt as f64;
                if pct < MIN_RESUME_PCT && saved_pct >= MIN_RESUME_PCT {
                    // Started and left before getting anywhere (skipping
                    // past it): keep where they were.
                    return Ok(false);
                } else if pct < MIN_RESUME_PCT {
                    d.playback_position_ticks = 0;
                    false
                } else if pct > MAX_RESUME_PCT
                    || pos >= rt
                    // Too short to resume: watching past the start counts.
                    || rt < MIN_RESUME_DURATION_SECONDS * TICKS_PER_SECOND
                {
                    d.playback_position_ticks = 0;
                    true
                } else {
                    d.playback_position_ticks = pos;
                    false
                }
            }
            // No runtime known: a stop counts as played, as upstream does.
            _ => {
                d.playback_position_ticks = 0;
                true
            }
        };
        // The play itself was counted when it started.
        if played {
            d.played = true;
            d.play_count = d.play_count.max(1);
        }
        d.last_played_at = Some(Utc::now());
        self.put_user_data(user, item, &d).await?;
        Ok(played)
    }

    /// What a user watched (movies, episodes, other videos) since `since`:
    /// stopped or finished plays from the play log, imported history
    /// included, plus the last play saved on each item. The two overlap;
    /// callers fold plays of one item close together.
    pub async fn watch_history(&self, user: JfId, since: DateTime<Utc>) -> Result<Vec<WatchRow>> {
        let since = since.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        let rows: Vec<(String, Option<String>, String, String)> = sqlx::query_as(
            "SELECT e.item_id, i.series_id, i.kind, e.occurred_at
             FROM play_events e JOIN items i ON i.id = e.item_id
             WHERE e.user_id = ?1 AND e.event IN ('stop', 'finish') AND e.occurred_at >= ?2
               AND i.kind IN ('Episode', 'Movie', 'Video')
             UNION ALL
             SELECT u.item_id, i.series_id, i.kind, u.last_played_at
             FROM user_item_data u JOIN items i ON i.id = u.item_id
             WHERE u.user_id = ?1 AND u.last_played_at >= ?2
               AND (u.played = 1 OR u.playback_position_ticks > 0)
               AND i.kind IN ('Episode', 'Movie', 'Video')",
        )
        .bind(user.to_n())
        .bind(since)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(item, series, kind, at)| {
                Some(WatchRow {
                    item: item.parse().ok()?,
                    series: series.and_then(|s| s.parse().ok()),
                    is_movie: kind == "Movie",
                    at: parse_time(&at),
                })
            })
            .collect())
    }

    /// Episodes played per series, all time.
    pub async fn played_episode_counts(&self, user: JfId) -> Result<HashMap<JfId, usize>> {
        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT i.series_id, COUNT(*)
             FROM user_item_data u JOIN items i ON i.id = u.item_id
             WHERE u.user_id = ? AND u.played = 1 AND i.kind = 'Episode'
               AND i.series_id IS NOT NULL
             GROUP BY i.series_id",
        )
        .bind(user.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(s, n)| Some((s.parse().ok()?, usize::try_from(n).ok()?)))
            .collect())
    }

    /// Series a user has watched episodes of, most recently watched first.
    pub async fn watched_series(&self, user: JfId) -> Result<Vec<(JfId, DateTime<Utc>)>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT i.series_id, MAX(u.last_played_at) AS lp
             FROM user_item_data u JOIN items i ON i.id = u.item_id
             WHERE u.user_id = ? AND u.played = 1 AND i.kind = 'Episode'
               AND i.series_id IS NOT NULL AND u.last_played_at IS NOT NULL
             GROUP BY i.series_id ORDER BY lp DESC",
        )
        .bind(user.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(s, t)| Some((s.parse().ok()?, parse_time(&t))))
            .collect())
    }

    /// The episode to watch next in a series: the first unplayed episode
    /// after the furthest one watched, skipping specials.
    pub async fn next_up_in_series(&self, user: JfId, series: JfId) -> Result<Option<JfId>> {
        let last: Option<(i64, i64)> = sqlx::query_as(
            "SELECT COALESCE(i.parent_index_number, 1), COALESCE(i.index_number, 0)
             FROM items i JOIN user_item_data u ON u.item_id = i.id AND u.user_id = ?
             WHERE i.series_id = ? AND i.kind = 'Episode' AND u.played = 1
               AND COALESCE(i.parent_index_number, 1) != 0
             ORDER BY 1 DESC, 2 DESC LIMIT 1",
        )
        .bind(user.to_n())
        .bind(series.to_n())
        .fetch_optional(&self.pool)
        .await?;
        let Some((season, episode)) = last else {
            return Ok(None);
        };
        let next: Option<(String,)> = sqlx::query_as(
            "SELECT i.id FROM items i
             LEFT JOIN user_item_data u ON u.item_id = i.id AND u.user_id = ?
             WHERE i.series_id = ? AND i.kind = 'Episode' AND i.is_virtual = 0
               AND i.primary_version_id IS NULL AND i.owner_id IS NULL
               AND COALESCE(u.played, 0) = 0
               AND COALESCE(i.parent_index_number, 1) != 0
               AND (COALESCE(i.parent_index_number, 1) > ?
                    OR (COALESCE(i.parent_index_number, 1) = ? AND COALESCE(i.index_number, 0) > ?))
             ORDER BY COALESCE(i.parent_index_number, 1), COALESCE(i.index_number, 0), i.sort_name
             LIMIT 1",
        )
        .bind(user.to_n())
        .bind(series.to_n())
        .bind(season)
        .bind(season)
        .bind(episode)
        .fetch_optional(&self.pool)
        .await?;
        Ok(next.and_then(|(id,)| id.parse().ok()))
    }

    /// For rewatching: the played episode after the one the user watched
    /// most recently, skipping specials.
    pub async fn rewatch_next_in_series(&self, user: JfId, series: JfId) -> Result<Option<JfId>> {
        let last: Option<(i64, i64)> = sqlx::query_as(
            "SELECT COALESCE(i.parent_index_number, 1), COALESCE(i.index_number_end, i.index_number, 0)
             FROM items i JOIN user_item_data u ON u.item_id = i.id AND u.user_id = ?
             WHERE i.series_id = ? AND i.kind = 'Episode' AND u.played = 1
               AND COALESCE(i.parent_index_number, 1) != 0
             ORDER BY u.last_played_at DESC, 1 DESC, 2 DESC LIMIT 1",
        )
        .bind(user.to_n())
        .bind(series.to_n())
        .fetch_optional(&self.pool)
        .await?;
        let Some((season, episode)) = last else {
            return Ok(None);
        };
        let next: Option<(String,)> = sqlx::query_as(
            "SELECT i.id FROM items i
             JOIN user_item_data u ON u.item_id = i.id AND u.user_id = ?
             WHERE i.series_id = ? AND i.kind = 'Episode' AND i.is_virtual = 0
               AND i.primary_version_id IS NULL AND i.owner_id IS NULL
               AND u.played = 1
               AND COALESCE(i.parent_index_number, 1) != 0
               AND (COALESCE(i.parent_index_number, 1) > ?
                    OR (COALESCE(i.parent_index_number, 1) = ? AND COALESCE(i.index_number, 0) > ?))
             ORDER BY COALESCE(i.parent_index_number, 1), COALESCE(i.index_number, 0), i.sort_name
             LIMIT 1",
        )
        .bind(user.to_n())
        .bind(series.to_n())
        .bind(season)
        .bind(season)
        .bind(episode)
        .fetch_optional(&self.pool)
        .await?;
        Ok(next.and_then(|(id,)| id.parse().ok()))
    }

    /// The first episode of a series (for "next up" on an unwatched show).
    pub async fn first_episode(&self, series: JfId) -> Result<Option<JfId>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT id FROM items
             WHERE series_id = ? AND kind = 'Episode' AND is_virtual = 0
               AND primary_version_id IS NULL AND owner_id IS NULL
               AND COALESCE(parent_index_number, 1) != 0
             ORDER BY COALESCE(parent_index_number, 1), COALESCE(index_number, 0), sort_name
             LIMIT 1",
        )
        .bind(series.to_n())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(id,)| id.parse().ok()))
    }
}

impl Db {
    /// Stored display preferences for a view and client.
    pub async fn display_preferences(
        &self,
        user: JfId,
        id: &str,
        client: &str,
    ) -> Result<Option<serde_json::Value>> {
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT value FROM display_preferences WHERE user_id = ? AND id = ? AND client = ?",
        )
        .bind(user.to_n())
        .bind(id)
        .bind(client)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|(v,)| serde_json::from_str(&v).ok()))
    }

    pub async fn set_display_preferences(
        &self,
        user: JfId,
        id: &str,
        client: &str,
        value: &serde_json::Value,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO display_preferences (user_id, id, client, value) VALUES (?, ?, ?, ?)
             ON CONFLICT(user_id, id, client) DO UPDATE SET value = excluded.value",
        )
        .bind(user.to_n())
        .bind(id)
        .bind(client)
        .bind(value.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Distinct genres, years and ratings among items matching a query.
    pub async fn item_filters(
        &self,
        library_ids: Option<&[JfId]>,
        parent: Option<JfId>,
        kinds: &[jf_core::item::ItemKind],
    ) -> Result<(Vec<String>, Vec<i32>, Vec<String>, Vec<String>)> {
        let ids: Vec<(Option<String>, Option<i64>, Option<String>)> = {
            let mut q = sqlx::QueryBuilder::new(
                "SELECT i.metadata, i.production_year, i.official_rating FROM items i
                 WHERE i.owner_id IS NULL AND i.primary_version_id IS NULL",
            );
            if let Some(p) = parent {
                q.push(" AND (i.library_id = ").push_bind(p.to_n());
                q.push(" OR i.parent_id = ").push_bind(p.to_n());
                q.push(" OR i.series_id = ").push_bind(p.to_n()).push(")");
            }
            if let Some(libs) = library_ids {
                q.push(" AND i.library_id IN (");
                let mut sep = q.separated(", ");
                for l in libs {
                    sep.push_bind(l.to_n());
                }
                if libs.is_empty() {
                    sep.push("NULL");
                }
                q.push(")");
            }
            if !kinds.is_empty() {
                q.push(" AND i.kind IN (");
                let mut sep = q.separated(", ");
                for k in kinds {
                    sep.push_bind(k.as_str());
                }
                q.push(")");
            }
            q.build_query_as().fetch_all(&self.pool).await?
        };
        let mut genres = std::collections::BTreeMap::new();
        let mut years = std::collections::BTreeSet::new();
        let mut ratings = std::collections::BTreeSet::new();
        let mut tags = std::collections::BTreeMap::new();
        for (meta, year, rating) in ids {
            if let Some(m) = meta.and_then(|m| serde_json::from_str::<serde_json::Value>(&m).ok()) {
                for (key, into) in [("Genres", &mut genres), ("Tags", &mut tags)] {
                    for g in m
                        .get(key)
                        .and_then(|g| g.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|g| g.as_str())
                    {
                        into.entry(g.to_lowercase()).or_insert_with(|| g.to_owned());
                    }
                }
            }
            if let Some(y) = year.and_then(|y| i32::try_from(y).ok()) {
                years.insert(y);
            }
            if let Some(r) = rating {
                ratings.insert(r);
            }
        }
        Ok((
            genres.into_values().collect(),
            years.into_iter().rev().collect(),
            ratings.into_iter().collect(),
            tags.into_values().collect(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn episode(db: &Db, series: &str, season: i32, ep: i32) -> JfId {
        let id = JfId::new_random();
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, series_id, parent_index_number,
                                index_number, is_folder, is_virtual, run_time_ticks,
                                created_at, updated_at)
             VALUES (?, 'Episode', ?, ?, ?, ?, ?, 0, 0, 36000000000, '', '')",
        )
        .bind(id.to_n())
        .bind(format!("E{ep}"))
        .bind(format!("e{ep:03}"))
        .bind(series)
        .bind(season)
        .bind(ep)
        .execute(&db.pool)
        .await
        .unwrap();
        id
    }

    #[tokio::test]
    async fn resume_rules_and_next_up() {
        let db = Db::open_in_memory().await.unwrap();
        let u = db
            .create_user("a", None, &json!({}), &json!({}))
            .await
            .unwrap()
            .id;
        let series = JfId::new_random();
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, is_folder, created_at, updated_at)
             VALUES (?, 'Series', 'S', 's', 1, '', '')",
        )
        .bind(series.to_n())
        .execute(&db.pool)
        .await
        .unwrap();
        let s = series.to_n();
        let e1 = episode(&db, &s, 1, 1).await;
        let e2 = episode(&db, &s, 1, 2).await;
        let e3 = episode(&db, &s, 2, 1).await;
        let _special = episode(&db, &s, 0, 1).await;

        assert_eq!(db.next_up_in_series(u, series).await.unwrap(), None);
        assert_eq!(db.first_episode(series).await.unwrap(), Some(e1));

        let hour = 3600 * TICKS_PER_SECOND;
        let stop = |p: i64| PlaybackStop {
            position_ticks: Some(p),
            run_time_ticks: Some(hour),
        };
        // 2% in: starts over, not played.
        assert!(!db.playback_stopped(u, e1, stop(hour / 50)).await.unwrap());
        assert_eq!(
            db.user_data(u, &[e1]).await.unwrap()[&e1].playback_position_ticks,
            0
        );
        // Half way: keeps the position.
        assert!(!db.playback_stopped(u, e1, stop(hour / 2)).await.unwrap());
        assert_eq!(
            db.user_data(u, &[e1]).await.unwrap()[&e1].playback_position_ticks,
            hour / 2
        );
        // Skipping through it later (a progress report and a stop 1% in)
        // keeps that position.
        db.set_progress(u, e1, hour / 100).await.unwrap();
        assert!(!db.playback_stopped(u, e1, stop(hour / 100)).await.unwrap());
        assert_eq!(
            db.user_data(u, &[e1]).await.unwrap()[&e1].playback_position_ticks,
            hour / 2
        );
        // Starting an unwatched one and leaving 1% in doesn't make a
        // resume point.
        db.set_progress(u, e2, hour / 100).await.unwrap();
        assert!(!db.playback_stopped(u, e2, stop(hour / 50)).await.unwrap());
        assert_eq!(
            db.user_data(u, &[e2]).await.unwrap()[&e2].playback_position_ticks,
            0
        );
        // 95%: played.
        assert!(
            db.playback_stopped(u, e1, stop(hour * 95 / 100))
                .await
                .unwrap()
        );
        let d = &db.user_data(u, &[e1]).await.unwrap()[&e1];
        assert!(d.played && d.play_count == 1 && d.playback_position_ticks == 0);

        assert_eq!(db.next_up_in_series(u, series).await.unwrap(), Some(e2));
        db.set_played(u, e2, true, None).await.unwrap();
        assert_eq!(db.next_up_in_series(u, series).await.unwrap(), Some(e3));
        assert_eq!(db.watched_series(u).await.unwrap()[0].0, series);

        let c = db.episode_counts(u, &[series], false).await.unwrap()[&series];
        assert_eq!((c.total, c.unplayed), (3, 1), "specials are not counted");

        // Marking the series unplayed clears every episode.
        db.set_played(u, series, false, None).await.unwrap();
        let c = db.episode_counts(u, &[series], false).await.unwrap()[&series];
        assert_eq!(c.unplayed, 3);
    }

    #[tokio::test]
    async fn history_survives_item_removal() {
        let db = Db::open_in_memory().await.unwrap();
        let u = db
            .create_user("a", None, &json!({}), &json!({}))
            .await
            .unwrap()
            .id;
        let e = episode(&db, "x", 1, 1).await;
        db.set_played(u, e, true, None).await.unwrap();
        sqlx::query("DELETE FROM items WHERE id = ?")
            .bind(e.to_n())
            .execute(&db.pool)
            .await
            .unwrap();
        let d = db.user_data(u, &[e]).await.unwrap();
        assert!(d[&e].played, "played state kept for when the file returns");
    }
}
