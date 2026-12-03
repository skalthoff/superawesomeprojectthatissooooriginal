use jf_core::id::JfId;

use chrono::{DateTime, Utc};

use crate::{Db, Result, now, parse_time};

/// Kinds of playback event recorded for recommendations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayEventKind {
    Start,
    Progress,
    Pause,
    Resume,
    Seek,
    Skip,
    Stop,
    Finish,
    Favorite,
    Unfavorite,
    Rate,
}

impl PlayEventKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Progress => "progress",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Seek => "seek",
            Self::Skip => "skip",
            Self::Stop => "stop",
            Self::Finish => "finish",
            Self::Favorite => "favorite",
            Self::Unfavorite => "unfavorite",
            Self::Rate => "rate",
        }
    }
}

/// One entry in the play-event log.
#[derive(Debug, Clone)]
pub struct PlayEvent<'a> {
    pub user_id: JfId,
    pub item_id: JfId,
    pub kind: PlayEventKind,
    pub play_session_id: Option<&'a str>,
    pub device_id: Option<&'a str>,
    pub client: Option<&'a str>,
    pub position_ticks: Option<i64>,
    pub duration_ticks: Option<i64>,
    pub detail: Option<serde_json::Value>,
}

impl Db {
    /// Append an event to the play log.
    pub async fn record_play_event(&self, e: &PlayEvent<'_>) -> Result<()> {
        sqlx::query(
            "INSERT INTO play_events
               (user_id, item_id, play_session_id, device_id, client, event,
                position_ticks, duration_ticks, detail, occurred_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(e.user_id.to_n())
        .bind(e.item_id.to_n())
        .bind(e.play_session_id)
        .bind(e.device_id)
        .bind(e.client)
        .bind(e.kind.as_str())
        .bind(e.position_ticks)
        .bind(e.duration_ticks)
        .bind(e.detail.as_ref().map(ToString::to_string))
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Number of events recorded for a user (used by tests and stats).
    pub async fn play_event_count(&self, user_id: JfId) -> Result<i64> {
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM play_events WHERE user_id = ?")
            .bind(user_id.to_n())
            .fetch_one(&self.pool)
            .await?;
        Ok(n)
    }
}

/// One finished playback, as Playback Reporting counts them: a stop
/// recorded by this server, or a row imported from the plugin's log.
#[derive(Debug, Clone, PartialEq)]
pub struct Play {
    pub row_id: i64,
    pub at: DateTime<Utc>,
    pub user_id: JfId,
    pub item_id: JfId,
    /// "Series - s01e02 - Episode" for episodes, as the plugin writes it.
    pub name: String,
    pub item_type: String,
    /// When playback began.
    pub started: DateTime<Utc>,
    /// The show, for episodes.
    pub series: Option<String>,
    pub client: String,
    pub method: String,
    pub device: String,
    /// Seconds actually played, pauses left out.
    pub seconds: i64,
}

#[derive(sqlx::FromRow)]
struct PlayRow {
    id: i64,
    user_id: String,
    item_id: String,
    client: Option<String>,
    position_ticks: Option<i64>,
    detail: Option<String>,
    occurred_at: String,
    kind: Option<String>,
    name: Option<String>,
    index_number: Option<i64>,
    parent_index_number: Option<i64>,
    series_name: Option<String>,
}

impl PlayRow {
    fn into_play(self) -> Option<Play> {
        let detail: serde_json::Value = self
            .detail
            .as_deref()
            .and_then(|d| serde_json::from_str(d).ok())
            .unwrap_or_default();
        let text = |k: &str| detail[k].as_str().map(str::to_owned);
        let imported = detail["Source"] == "PlaybackReporting";
        let seconds = if imported {
            self.position_ticks.unwrap_or(0) / 10_000_000
        } else {
            detail["PlayDuration"].as_i64().unwrap_or(0)
        };
        let item_type = self
            .kind
            .clone()
            .or_else(|| text("ItemType"))
            .unwrap_or_default();
        let (name, series) = if imported || self.name.is_none() {
            let name = text("ItemName").or(self.name.clone()).unwrap_or_default();
            let series = (item_type == "Episode")
                .then(|| name.split_once(" - ").map(|(s, _)| s.to_owned()))
                .flatten();
            (name, series)
        } else {
            let own = self.name.clone().unwrap_or_default();
            match (&self.series_name, item_type.as_str()) {
                (Some(series), "Episode") => (
                    format!(
                        "{series} - s{:02}e{:02} - {own}",
                        self.parent_index_number.unwrap_or(0),
                        self.index_number.unwrap_or(0)
                    ),
                    Some(series.clone()),
                ),
                _ => (own, None),
            }
        };
        let at = parse_time(&self.occurred_at);
        // The plugin logged plays when they began; this server logs them
        // when they stop, with the start in the detail.
        let started = if imported {
            at
        } else {
            text("PlayStarted")
                .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
                .map_or_else(
                    || at - chrono::Duration::seconds(seconds.max(0)),
                    |t| t.with_timezone(&Utc),
                )
        };
        Some(Play {
            row_id: self.id,
            at,
            started,
            user_id: self.user_id.parse().ok()?,
            item_id: self.item_id.parse().ok()?,
            name,
            item_type,
            series,
            client: self.client.unwrap_or_default(),
            method: text("PlaybackMethod").unwrap_or_default(),
            device: text("DeviceName").unwrap_or_default(),
            seconds: seconds.max(0),
        })
    }
}

impl Db {
    /// Finished playbacks from `from` up to (not including) `to`, oldest
    /// first.
    pub async fn plays_between(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Play>> {
        let rows: Vec<PlayRow> = sqlx::query_as(
            "SELECT e.id, e.user_id, e.item_id, e.client, e.position_ticks, e.detail,
                    e.occurred_at, i.kind, i.name, i.index_number, i.parent_index_number,
                    s.name AS series_name
             FROM play_events e
             LEFT JOIN items i ON i.id = e.item_id
             LEFT JOIN items s ON s.id = i.series_id
             WHERE e.event IN ('stop', 'finish')
               AND e.occurred_at >= ? AND e.occurred_at < ?
             ORDER BY e.occurred_at, e.id",
        )
        .bind(stamp(from))
        .bind(stamp(to))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().filter_map(PlayRow::into_play).collect())
    }

    /// A playback so far: seconds played since its start was reported,
    /// pauses left out, and how the client said it was playing. The start
    /// is the last one for this user and item with the same play session
    /// (or device, when the client sent no session).
    pub async fn playback_so_far(
        &self,
        user: JfId,
        item: JfId,
        play_session_id: Option<&str>,
        device_id: Option<&str>,
        until: DateTime<Utc>,
    ) -> Result<PlaybackSoFar> {
        let events: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT event, occurred_at, detail FROM play_events
             WHERE user_id = ?1 AND item_id = ?2
               AND event IN ('start', 'pause', 'resume')
               AND occurred_at >= (
                   SELECT MAX(occurred_at) FROM play_events
                   WHERE user_id = ?1 AND item_id = ?2 AND event = 'start'
                     AND (?3 IS NULL OR play_session_id = ?3)
                     AND (?3 IS NOT NULL OR ?4 IS NULL OR device_id = ?4))
               AND (?3 IS NULL OR play_session_id = ?3)
               AND (?3 IS NOT NULL OR ?4 IS NULL OR device_id = ?4)
             ORDER BY occurred_at, id",
        )
        .bind(user.to_n())
        .bind(item.to_n())
        .bind(play_session_id)
        .bind(device_id)
        .fetch_all(&self.pool)
        .await?;
        let mut total = chrono::TimeDelta::zero();
        let mut running_since: Option<DateTime<Utc>> = None;
        let mut play_method = None;
        let mut started = None;
        for (event, at, detail) in events {
            let at = parse_time(&at);
            started.get_or_insert(at);
            if let Some(m) = detail
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .and_then(|d| d["PlayMethod"].as_str().map(str::to_owned))
            {
                play_method = Some(m);
            }
            match event.as_str() {
                "start" | "resume" => {
                    running_since.get_or_insert(at);
                }
                _ => {
                    if let Some(since) = running_since.take() {
                        total += at - since;
                    }
                }
            }
        }
        if let Some(since) = running_since {
            total += until - since;
        }
        Ok(PlaybackSoFar {
            seconds: total.num_seconds().max(0),
            play_method,
            started,
        })
    }
}

/// See [`Db::playback_so_far`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaybackSoFar {
    pub seconds: i64,
    /// The last `PlayMethod` a report gave.
    pub play_method: Option<String>,
    /// When the start was reported.
    pub started: Option<DateTime<Utc>>,
}

fn stamp(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn records_events_against_items() {
        let db = Db::open_in_memory().await.unwrap();
        let u = db
            .create_user("a", None, &json!({}), &json!({}))
            .await
            .unwrap();
        let item = JfId::new_random();
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, created_at, updated_at)
             VALUES (?, 'Audio', 't', 't', ?, ?)",
        )
        .bind(item.to_n())
        .bind(now())
        .bind(now())
        .execute(&db.pool)
        .await
        .unwrap();
        for kind in [PlayEventKind::Start, PlayEventKind::Skip] {
            db.record_play_event(&PlayEvent {
                user_id: u.id,
                item_id: item,
                kind,
                play_session_id: Some("ps"),
                device_id: None,
                client: Some("Finamp"),
                position_ticks: Some(10),
                duration_ticks: Some(100),
                detail: None,
            })
            .await
            .unwrap();
        }
        assert_eq!(db.play_event_count(u.id).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn plays_and_seconds_played() {
        let db = Db::open_in_memory().await.unwrap();
        let u = db
            .create_user("a", None, &json!({}), &json!({}))
            .await
            .unwrap();
        let movie = JfId::new_random();
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, created_at, updated_at)
             VALUES (?, 'Movie', 'Alien', 'alien', ?, ?)",
        )
        .bind(movie.to_n())
        .bind(now())
        .bind(now())
        .execute(&db.pool)
        .await
        .unwrap();
        let t = |m: i64| {
            DateTime::parse_from_rfc3339("2026-12-01T20:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
                + chrono::Duration::minutes(m)
        };
        // Played 10 minutes, paused 5, played 15 more.
        for (event, m) in [("start", 0), ("pause", 10), ("resume", 15)] {
            db.import_play_event(u.id, movie, event, Some("d"), None, None, None, None, t(m))
                .await
                .unwrap();
        }
        // Another device's start doesn't count.
        db.import_play_event(
            u.id,
            movie,
            "start",
            Some("other"),
            None,
            None,
            None,
            None,
            t(20),
        )
        .await
        .unwrap();
        let so_far = db
            .playback_so_far(u.id, movie, None, Some("d"), t(30))
            .await
            .unwrap();
        assert_eq!(so_far.seconds, 25 * 60);
        assert_eq!(so_far.started, Some(t(0)));

        // A stop recorded here, and one imported from the plugin for an
        // item that is gone.
        db.import_play_event(
            u.id,
            movie,
            "stop",
            Some("d"),
            Some("Jellyfin Web"),
            Some(1),
            None,
            Some(&json!({"PlayDuration": 1500, "PlaybackMethod": "Transcode", "DeviceName": "Firefox"})),
            t(30),
        )
        .await
        .unwrap();
        db.import_play_event(
            u.id,
            JfId::new_random(),
            "stop",
            None,
            Some("Infuse"),
            Some(600 * 10_000_000),
            None,
            Some(&json!({"Source": "PlaybackReporting", "ItemName": "Show - s01e02 - Two", "ItemType": "Episode", "PlaybackMethod": "DirectPlay", "DeviceName": "TV"})),
            t(-60),
        )
        .await
        .unwrap();
        let plays = db.plays_between(t(-120), t(120)).await.unwrap();
        assert_eq!(plays.len(), 2);
        assert_eq!(plays[0].name, "Show - s01e02 - Two");
        assert_eq!(plays[0].series.as_deref(), Some("Show"));
        assert_eq!(plays[0].seconds, 600);
        assert_eq!(plays[0].device, "TV");
        assert_eq!(plays[1].name, "Alien");
        assert_eq!(plays[1].item_type, "Movie");
        assert_eq!(plays[1].seconds, 1500);
        assert_eq!(plays[1].method, "Transcode");
        assert!(db.plays_between(t(31), t(120)).await.unwrap().is_empty());
    }
}
