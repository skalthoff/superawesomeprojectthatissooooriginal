//! Lyrics kept in the database: fetched from LRCLIB or uploaded.

use std::collections::HashSet;

use jf_core::id::JfId;

use crate::{Db, Result, now, parse_time};

/// A stored lyrics lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLyrics {
    pub source: String,
    pub remote_id: Option<String>,
    /// `None` when the lookup found nothing.
    pub content: Option<String>,
    pub fetched_at: chrono::DateTime<chrono::Utc>,
}

impl Db {
    /// The stored lyrics (or empty lookup) for a track.
    pub async fn stored_lyrics(&self, item: JfId) -> Result<Option<StoredLyrics>> {
        let row: Option<(String, Option<String>, Option<String>, String)> = sqlx::query_as(
            "SELECT source, remote_id, content, fetched_at FROM lyrics WHERE item_id = ?",
        )
        .bind(item.to_n())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(source, remote_id, content, at)| StoredLyrics {
            source,
            remote_id,
            content,
            fetched_at: parse_time(&at),
        }))
    }

    /// Store lyrics for a track, or `None` content for "nothing found".
    pub async fn store_lyrics(
        &self,
        item: JfId,
        source: &str,
        remote_id: Option<&str>,
        content: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO lyrics (item_id, source, remote_id, content, fetched_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (item_id) DO UPDATE SET source = excluded.source,
                remote_id = excluded.remote_id, content = excluded.content,
                fetched_at = excluded.fetched_at",
        )
        .bind(item.to_n())
        .bind(source)
        .bind(remote_id)
        .bind(content)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Forget a track's stored lyrics.
    pub async fn delete_stored_lyrics(&self, item: JfId) -> Result<bool> {
        let r = sqlx::query("DELETE FROM lyrics WHERE item_id = ?")
            .bind(item.to_n())
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected() > 0)
    }

    /// Which of these tracks have stored lyrics with content.
    pub async fn have_stored_lyrics(&self, ids: &[JfId]) -> Result<HashSet<JfId>> {
        let mut out = HashSet::new();
        for chunk in ids.chunks(500) {
            let mut q = sqlx::QueryBuilder::new(
                "SELECT item_id FROM lyrics WHERE content IS NOT NULL AND item_id IN (",
            );
            let mut sep = q.separated(", ");
            for id in chunk {
                sep.push_bind(id.to_n());
            }
            q.push(")");
            let rows: Vec<(String,)> = q.build_query_as().fetch_all(&self.pool).await?;
            out.extend(rows.into_iter().filter_map(|(i,)| i.parse::<JfId>().ok()));
        }
        Ok(out)
    }
}
