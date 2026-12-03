//! Writes for importing another server's data, keeping its ids, tokens
//! and timestamps.

use chrono::{DateTime, Utc};
use jf_core::id::JfId;

use crate::{Db, Result, now};

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

/// A user as another server stored it.
#[derive(Debug, Clone)]
pub struct ImportedUser {
    pub id: JfId,
    pub name: String,
    /// The other server's hash, verified and upgraded at first login.
    pub password_hash: Option<String>,
    pub policy: serde_json::Value,
    pub configuration: serde_json::Value,
    pub created_at: Option<DateTime<Utc>>,
    pub last_login_at: Option<DateTime<Utc>>,
    pub last_activity_at: Option<DateTime<Utc>>,
}

/// A logged-in device as another server stored it.
#[derive(Debug, Clone)]
pub struct ImportedSession {
    pub token: String,
    pub user_id: JfId,
    pub device_id: String,
    pub device_name: String,
    pub client: String,
    pub app_version: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
}

impl Db {
    /// Insert a user with its original id. Returns false if the id or name
    /// is taken.
    pub async fn import_user(&self, u: &ImportedUser) -> Result<bool> {
        let r = sqlx::query(
            "INSERT INTO users (id, name, password_hash, policy, configuration, created_at,
                                last_login_at, last_activity_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT DO NOTHING",
        )
        .bind(u.id.to_n())
        .bind(&u.name)
        .bind(&u.password_hash)
        .bind(u.policy.to_string())
        .bind(u.configuration.to_string())
        .bind(u.created_at.map_or_else(now, ts))
        .bind(u.last_login_at.map(ts))
        .bind(u.last_activity_at.map(ts))
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    /// Insert a session under its original token, so the device stays
    /// logged in. Only the first session per user and device is kept.
    pub async fn import_session(&self, s: &ImportedSession) -> Result<bool> {
        let r = sqlx::query(
            "INSERT INTO sessions (token, user_id, device_id, device_name, client, app_version,
                                   created_at, last_used_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT DO NOTHING",
        )
        .bind(&s.token)
        .bind(s.user_id.to_n())
        .bind(&s.device_id)
        .bind(&s.device_name)
        .bind(&s.client)
        .bind(&s.app_version)
        .bind(ts(s.created_at))
        .bind(ts(s.last_used_at))
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    pub async fn import_api_key(
        &self,
        token: &str,
        name: &str,
        created_at: Option<DateTime<Utc>>,
    ) -> Result<bool> {
        let r = sqlx::query(
            "INSERT INTO api_keys (token, name, created_at) VALUES (?, ?, ?)
             ON CONFLICT DO NOTHING",
        )
        .bind(token)
        .bind(name)
        .bind(created_at.map_or_else(now, ts))
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    /// Append a play event with its original time.
    #[allow(clippy::too_many_arguments)]
    pub async fn import_play_event(
        &self,
        user: JfId,
        item: JfId,
        event: &str,
        device_id: Option<&str>,
        client: Option<&str>,
        position_ticks: Option<i64>,
        duration_ticks: Option<i64>,
        detail: Option<&serde_json::Value>,
        at: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO play_events
               (user_id, item_id, device_id, client, event, position_ticks, duration_ticks,
                detail, occurred_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(user.to_n())
        .bind(item.to_n())
        .bind(device_id)
        .bind(client)
        .bind(event)
        .bind(position_ticks)
        .bind(duration_ticks)
        .bind(detail.map(ToString::to_string))
        .bind(ts(at))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Fields a user locked against metadata changes (`["All"]` for all).
    pub async fn set_locked_fields(&self, id: JfId, fields: &[String]) -> Result<()> {
        sqlx::query("UPDATE items SET locked_fields = ? WHERE id = ?")
            .bind(
                (!fields.is_empty())
                    .then(|| serde_json::to_string(fields))
                    .transpose()?,
            )
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Ids of every item in the database, for matching imported data.
    pub async fn all_item_ids(&self) -> Result<std::collections::HashSet<JfId>> {
        let rows: Vec<(String,)> = sqlx::query_as("SELECT id FROM items")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().filter_map(|(i,)| i.parse().ok()).collect())
    }

    /// Item ids by path, for matching items whose id differs.
    pub async fn item_ids_by_path(&self) -> Result<std::collections::HashMap<String, JfId>> {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT path, id FROM items WHERE path IS NOT NULL")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(p, i)| Some((p, i.parse().ok()?)))
            .collect())
    }
}

impl Db {
    /// Keep an item's original "date added", so imported libraries don't
    /// all look new.
    pub async fn set_item_created(&self, id: JfId, at: DateTime<Utc>) -> Result<()> {
        sqlx::query("UPDATE items SET created_at = ? WHERE id = ?")
            .bind(ts(at))
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Store a media segment (intro, credits, ...).
    pub async fn upsert_media_segment(
        &self,
        id: JfId,
        item: JfId,
        kind: &str,
        start_ticks: i64,
        end_ticks: i64,
        provider: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO media_segments (id, item_id, kind, start_ticks, end_ticks, provider)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET kind = excluded.kind,
                start_ticks = excluded.start_ticks, end_ticks = excluded.end_ticks,
                provider = excluded.provider",
        )
        .bind(id.to_n())
        .bind(item.to_n())
        .bind(kind)
        .bind(start_ticks)
        .bind(end_ticks)
        .bind(provider)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// An item's segments, in time order.
    pub async fn media_segments(&self, item: JfId) -> Result<Vec<(JfId, String, i64, i64)>> {
        let rows: Vec<(String, String, i64, i64)> = sqlx::query_as(
            "SELECT id, kind, start_ticks, end_ticks FROM media_segments
             WHERE item_id = ? ORDER BY start_ticks",
        )
        .bind(item.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(i, k, s, e)| Some((i.parse().ok()?, k, s, e)))
            .collect())
    }
}
