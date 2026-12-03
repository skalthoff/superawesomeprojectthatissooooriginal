use jf_core::id::JfId;

use crate::{Db, Result, now};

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
    async fn rejects_unknown_item() {
        let db = Db::open_in_memory().await.unwrap();
        let u = db
            .create_user("a", None, &json!({}), &json!({}))
            .await
            .unwrap();
        let r = db
            .record_play_event(&PlayEvent {
                user_id: u.id,
                item_id: JfId::new_random(),
                kind: PlayEventKind::Start,
                play_session_id: None,
                device_id: None,
                client: None,
                position_ticks: None,
                duration_ticks: None,
                detail: None,
            })
            .await;
        assert!(r.is_err());
    }
}
