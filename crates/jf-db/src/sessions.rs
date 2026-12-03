use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use sqlx::FromRow;

use crate::{Db, Result, now, parse_time};

/// A logged-in device.
#[derive(Debug, Clone)]
pub struct Session {
    pub token: String,
    pub user_id: JfId,
    pub device_id: String,
    pub device_name: String,
    pub client: String,
    pub app_version: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: DateTime<Utc>,
}

/// What a client tells us about itself when logging in.
#[derive(Debug, Clone)]
pub struct NewSession<'a> {
    pub user_id: JfId,
    pub device_id: &'a str,
    pub device_name: &'a str,
    pub client: &'a str,
    pub app_version: &'a str,
}

#[derive(FromRow)]
struct SessionRow {
    token: String,
    user_id: String,
    device_id: String,
    device_name: String,
    client: String,
    app_version: String,
    created_at: String,
    last_used_at: String,
}

impl From<SessionRow> for Session {
    fn from(r: SessionRow) -> Self {
        Self {
            token: r.token,
            user_id: r.user_id.parse().unwrap_or_default(),
            device_id: r.device_id,
            device_name: r.device_name,
            client: r.client,
            app_version: r.app_version,
            created_at: parse_time(&r.created_at),
            last_used_at: parse_time(&r.last_used_at),
        }
    }
}

impl Db {
    /// Store a session under `token`. Logging in again from the same device
    /// replaces that device's old token, as upstream does.
    pub async fn create_session(&self, token: &str, s: &NewSession<'_>) -> Result<Session> {
        let t = now();
        let mut tx = self.write_tx().await?;
        sqlx::query("DELETE FROM sessions WHERE user_id = ? AND device_id = ?")
            .bind(s.user_id.to_n())
            .bind(s.device_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO sessions
               (token, user_id, device_id, device_name, client, app_version, created_at, last_used_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(token)
        .bind(s.user_id.to_n())
        .bind(s.device_id)
        .bind(s.device_name)
        .bind(s.client)
        .bind(s.app_version)
        .bind(&t)
        .bind(&t)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Session {
            token: token.to_owned(),
            user_id: s.user_id,
            device_id: s.device_id.to_owned(),
            device_name: s.device_name.to_owned(),
            client: s.client.to_owned(),
            app_version: s.app_version.to_owned(),
            created_at: parse_time(&t),
            last_used_at: parse_time(&t),
        })
    }

    /// Look up a session by token and mark it used. Every request does
    /// this, so it only reads: the time is written at most once a minute,
    /// in the background, and a request never waits behind a long write
    /// (a library refresh) for it.
    pub async fn touch_session(&self, token: &str) -> Result<Option<Session>> {
        let Some(mut session) = self.session(token).await? else {
            return Ok(None);
        };
        let now = chrono::Utc::now();
        let due = now - session.last_used_at > chrono::TimeDelta::seconds(60)
            && self
                .touching
                .lock()
                .is_ok_and(|mut t| t.insert(token.to_owned()));
        if due {
            session.last_used_at = now;
            let pool = self.pool.clone();
            let touching = self.touching.clone();
            let token = token.to_owned();
            let stamp = now.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
            tokio::spawn(async move {
                if let Err(e) = sqlx::query("UPDATE sessions SET last_used_at = ? WHERE token = ?")
                    .bind(stamp)
                    .bind(&token)
                    .execute(&pool)
                    .await
                {
                    tracing::debug!(error = %e, "marking a session used");
                }
                if let Ok(mut t) = touching.lock() {
                    t.remove(&token);
                }
            });
        }
        Ok(Some(session))
    }

    /// A session by token, without marking it used.
    pub async fn session(&self, token: &str) -> Result<Option<Session>> {
        let row: Option<SessionRow> = sqlx::query_as(
            "SELECT token, user_id, device_id, device_name, client, app_version, created_at,
                    last_used_at
             FROM sessions WHERE token = ?",
        )
        .bind(token)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Session::from))
    }

    /// Sessions used since `since`, most recent first.
    pub async fn sessions_since(&self, since: DateTime<Utc>) -> Result<Vec<Session>> {
        let rows: Vec<SessionRow> = sqlx::query_as(
            "SELECT token, user_id, device_id, device_name, client, app_version, created_at,
                    last_used_at
             FROM sessions WHERE last_used_at >= ? ORDER BY last_used_at DESC",
        )
        .bind(since.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Session::from).collect())
    }

    pub async fn delete_session(&self, token: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token = ?")
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Sign a device out for every user. Returns the tokens removed.
    pub async fn delete_device(&self, device_id: &str) -> Result<Vec<String>> {
        let rows: Vec<(String,)> =
            sqlx::query_as("DELETE FROM sessions WHERE device_id = ? RETURNING token")
                .bind(device_id)
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().map(|(t,)| t).collect())
    }

    /// Server API keys: token, app name and creation time, oldest first.
    pub async fn api_keys(&self) -> Result<Vec<(String, String, DateTime<Utc>)>> {
        let rows: Vec<(String, String, String)> =
            sqlx::query_as("SELECT token, name, created_at FROM api_keys ORDER BY created_at")
                .fetch_all(&self.pool)
                .await?;
        Ok(rows
            .into_iter()
            .map(|(t, n, c)| (t, n, parse_time(&c)))
            .collect())
    }

    pub async fn create_api_key(&self, token: &str, name: &str) -> Result<()> {
        sqlx::query("INSERT INTO api_keys (token, name, created_at) VALUES (?, ?, ?)")
            .bind(token)
            .bind(name)
            .bind(now())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_api_key(&self, token: &str) -> Result<()> {
        sqlx::query("DELETE FROM api_keys WHERE token = ?")
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// True if `token` is a server API key.
    pub async fn is_api_key(&self, token: &str) -> Result<bool> {
        let row: Option<(i64,)> = sqlx::query_as("SELECT 1 FROM api_keys WHERE token = ?")
            .bind(token)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn relogin_from_same_device_replaces_token() {
        let db = Db::open_in_memory().await.unwrap();
        let u = db
            .create_user("a", None, &json!({}), &json!({}))
            .await
            .unwrap();
        let ns = NewSession {
            user_id: u.id,
            device_id: "dev1",
            device_name: "Phone",
            client: "Finamp",
            app_version: "1.0",
        };
        db.create_session("t1", &ns).await.unwrap();
        db.create_session("t2", &ns).await.unwrap();
        assert!(db.touch_session("t1").await.unwrap().is_none());
        let s = db.touch_session("t2").await.unwrap().unwrap();
        assert_eq!(s.user_id, u.id);
        assert_eq!(s.client, "Finamp");
    }
}
