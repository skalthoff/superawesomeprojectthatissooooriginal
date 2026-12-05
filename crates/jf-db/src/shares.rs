//! Public share links.

use chrono::{DateTime, Utc};
use jf_core::id::JfId;

use crate::{Db, Result, now, parse_time};

/// A share link.
#[derive(Debug, Clone, PartialEq)]
pub struct Share {
    pub token: String,
    pub user_id: JfId,
    pub item_id: JfId,
    /// Service links worked out when shared: `{"spotify": url, ...}`.
    pub links: serde_json::Value,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub views: i64,
}

type Row = (String, String, String, String, String, Option<String>, i64);

fn share(r: Row) -> Option<Share> {
    Some(Share {
        token: r.0,
        user_id: r.1.parse().ok()?,
        item_id: r.2.parse().ok()?,
        links: serde_json::from_str(&r.3).unwrap_or_default(),
        created_at: parse_time(&r.4),
        expires_at: r.5.as_deref().map(parse_time),
        views: r.6,
    })
}

const COLS: &str = "token, user_id, item_id, links, created_at, expires_at, views";

impl Db {
    pub async fn create_share(
        &self,
        token: &str,
        user: JfId,
        item: JfId,
        links: &serde_json::Value,
        expires_at: Option<DateTime<Utc>>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO shares (token, user_id, item_id, links, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(token)
        .bind(user.to_n())
        .bind(item.to_n())
        .bind(links.to_string())
        .bind(now())
        .bind(expires_at.map(|e| e.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A live share (not expired), counting the view.
    pub async fn open_share(&self, token: &str) -> Result<Option<Share>> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "UPDATE shares SET views = views + 1 WHERE token = ?
                AND (expires_at IS NULL OR expires_at > ?) RETURNING {COLS}"
        ))
        .bind(token)
        .bind(now())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(share))
    }

    /// A live share, without counting a view (for its cover image).
    pub async fn share(&self, token: &str) -> Result<Option<Share>> {
        let row: Option<Row> = sqlx::query_as(&format!(
            "SELECT {COLS} FROM shares WHERE token = ?
                AND (expires_at IS NULL OR expires_at > ?)"
        ))
        .bind(token)
        .bind(now())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(share))
    }

    /// A user's shares, newest first.
    pub async fn user_shares(&self, user: JfId) -> Result<Vec<Share>> {
        let rows: Vec<Row> = sqlx::query_as(&format!(
            "SELECT {COLS} FROM shares WHERE user_id = ? ORDER BY created_at DESC"
        ))
        .bind(user.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().filter_map(share).collect())
    }

    /// Delete a share. True when the user had it.
    pub async fn delete_share(&self, user: JfId, token: &str) -> Result<bool> {
        let r = sqlx::query("DELETE FROM shares WHERE user_id = ? AND token = ?")
            .bind(user.to_n())
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }
}
