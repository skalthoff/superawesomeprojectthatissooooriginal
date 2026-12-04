//! What the library scheduled tasks work through: tracks without lyrics or
//! loudness, videos that may lack subtitles.

use jf_core::id::JfId;

use crate::{Db, Result, now};

/// A track to measure, with what's needed to find it again.
#[derive(Debug, Clone)]
pub struct LoudnessTarget {
    pub id: JfId,
    pub path: String,
    pub album_id: Option<JfId>,
    pub run_time_ticks: Option<i64>,
}

fn ids(rows: Vec<String>) -> Vec<JfId> {
    rows.into_iter().filter_map(|r| r.parse().ok()).collect()
}

fn stamp(t: chrono::DateTime<chrono::Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

impl Db {
    /// Tracks of a library with no lyrics lookup on record, or whose last
    /// lookup found nothing before `retry_before`; ids after `after`, in
    /// id order, at most `limit`.
    pub async fn tracks_needing_lyrics(
        &self,
        library: JfId,
        retry_before: chrono::DateTime<chrono::Utc>,
        after: Option<JfId>,
        limit: i64,
    ) -> Result<Vec<JfId>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT i.id FROM items i LEFT JOIN lyrics l ON l.item_id = i.id
             WHERE i.library_id = ? AND i.kind = 'Audio' AND i.path IS NOT NULL
               AND i.lyric_path IS NULL
               AND COALESCE(json_extract(i.metadata, '$.HasEmbeddedLyrics'), 0) = 0
               AND (l.item_id IS NULL OR (l.content IS NULL AND l.fetched_at < ?))
               AND i.id > ?
             ORDER BY i.id LIMIT ?",
        )
        .bind(library.to_n())
        .bind(stamp(retry_before))
        .bind(after.map(|a| a.to_n()).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids(rows))
    }

    /// Tracks of a library with no measured loudness (`LUFS`), skipping
    /// files that failed before; ids after `after`, at most `limit`.
    pub async fn tracks_needing_loudness(
        &self,
        library: JfId,
        after: Option<JfId>,
        limit: i64,
    ) -> Result<Vec<LoudnessTarget>> {
        let rows: Vec<(String, String, Option<String>, Option<i64>)> = sqlx::query_as(
            "SELECT id, path, album_id, run_time_ticks FROM items
             WHERE library_id = ? AND kind = 'Audio' AND path IS NOT NULL
               AND json_extract(metadata, '$.LUFS') IS NULL
               AND json_extract(metadata, '$.LufsFailed') IS NULL
               AND json_extract(metadata, '$.NormalizationGain') IS NULL
               AND id > ?
             ORDER BY id LIMIT ?",
        )
        .bind(library.to_n())
        .bind(after.map(|a| a.to_n()).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, path, album, rt)| {
                Some(LoudnessTarget {
                    id: id.parse().ok()?,
                    path,
                    album_id: album.and_then(|a| a.parse().ok()),
                    run_time_ticks: rt,
                })
            })
            .collect())
    }

    /// Each track's measured loudness and run time on an album, for the
    /// album's own figure. `None` loudness for tracks not measured yet.
    pub async fn album_loudness(&self, album: JfId) -> Result<Vec<(Option<f64>, Option<i64>)>> {
        Ok(sqlx::query_as(
            "SELECT json_extract(metadata, '$.LUFS'), run_time_ticks FROM items
             WHERE album_id = ? AND kind = 'Audio'",
        )
        .bind(album.to_n())
        .fetch_all(&self.pool)
        .await?)
    }

    /// Set one key of an item's metadata JSON (`LUFS`, ...), leaving the
    /// rest as it is.
    pub async fn set_metadata_value(
        &self,
        item: JfId,
        key: &str,
        value: &serde_json::Value,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE items SET metadata = json_set(COALESCE(metadata, '{}'), ?, json(?))
             WHERE id = ?",
        )
        .bind(format!("$.{key}"))
        .bind(value.to_string())
        .bind(item.to_n())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Movies and episodes of a library with a file; ids after `after`, at
    /// most `limit`.
    pub async fn videos_in_library(
        &self,
        library: JfId,
        after: Option<JfId>,
        limit: i64,
    ) -> Result<Vec<JfId>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM items
             WHERE library_id = ? AND kind IN ('Movie', 'Episode')
               AND path IS NOT NULL AND owner_id IS NULL AND id > ?
             ORDER BY id LIMIT ?",
        )
        .bind(library.to_n())
        .bind(after.map(|a| a.to_n()).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(ids(rows))
    }

    /// When a subtitle download for this item and language was last tried,
    /// if it was.
    pub async fn subtitle_attempt(
        &self,
        item: JfId,
        language: &str,
    ) -> Result<Option<(chrono::DateTime<chrono::Utc>, String)>> {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT tried_at, outcome FROM subtitle_attempts WHERE item_id = ? AND language = ?",
        )
        .bind(item.to_n())
        .bind(language)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(t, o)| (crate::parse_time(&t), o)))
    }

    /// Record a subtitle download attempt.
    pub async fn record_subtitle_attempt(
        &self,
        item: JfId,
        language: &str,
        outcome: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO subtitle_attempts (item_id, language, tried_at, outcome)
             VALUES (?, ?, ?, ?)
             ON CONFLICT (item_id, language) DO UPDATE
               SET tried_at = excluded.tried_at, outcome = excluded.outcome",
        )
        .bind(item.to_n())
        .bind(language)
        .bind(now())
        .bind(outcome)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

impl Db {
    /// Videos with chapters in libraries that turn chapter images on
    /// (`EnableChapterImageExtraction`, off unless set): id, path, the
    /// probe, and the file's mtime. Ids after `after`, at most `limit`.
    pub async fn chapter_image_videos(
        &self,
        after: Option<JfId>,
        limit: i64,
    ) -> Result<Vec<(JfId, String, serde_json::Value)>> {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT i.id, i.path, i.media_info FROM items i
             JOIN libraries l ON l.id = i.library_id
             WHERE i.kind IN ('Movie', 'Episode', 'MusicVideo', 'Video')
               AND i.path IS NOT NULL AND i.media_info IS NOT NULL
               AND json_extract(l.options, '$.EnableChapterImageExtraction') = 1
               AND json_array_length(i.media_info, '$.Chapters') > 0
               AND i.id > ?
             ORDER BY i.id LIMIT ?",
        )
        .bind(after.map(|a| a.to_n()).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, path, mi)| {
                Some((id.parse().ok()?, path, serde_json::from_str(&mi).ok()?))
            })
            .collect())
    }

    /// Every video file with a probe: path and probe, ids after `after`.
    pub async fn probed_videos(
        &self,
        after: Option<JfId>,
        limit: i64,
    ) -> Result<Vec<(JfId, String, serde_json::Value)>> {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT id, path, media_info FROM items
             WHERE kind IN ('Movie', 'Episode', 'MusicVideo', 'Video')
               AND path IS NOT NULL AND media_info IS NOT NULL
               AND (video_type IS NULL OR video_type = 'VideoFile')
               AND id > ?
             ORDER BY id LIMIT ?",
        )
        .bind(after.map(|a| a.to_n()).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, path, mi)| {
                Some((id.parse().ok()?, path, serde_json::from_str(&mi).ok()?))
            })
            .collect())
    }

    /// Stored keyframes of a file, if they were found for this size and
    /// mtime.
    pub async fn stored_keyframes(
        &self,
        path: &str,
        size: i64,
        mtime: i64,
    ) -> Result<Option<Vec<f64>>> {
        let row: Option<String> = sqlx::query_scalar(
            "SELECT times FROM keyframes WHERE path = ? AND size = ? AND mtime = ?",
        )
        .bind(path)
        .bind(size)
        .bind(mtime)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|t| serde_json::from_str(&t).ok()))
    }

    /// Remember a file's keyframes.
    pub async fn store_keyframes(
        &self,
        path: &str,
        size: i64,
        mtime: i64,
        times: &[f64],
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO keyframes (path, size, mtime, times) VALUES (?, ?, ?, ?)
             ON CONFLICT (path) DO UPDATE
               SET size = excluded.size, mtime = excluded.mtime, times = excluded.times",
        )
        .bind(path)
        .bind(size)
        .bind(mtime)
        .bind(serde_json::to_string(times).unwrap_or_else(|_| "[]".into()))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Forget keyframes of files no item points at any more. Returns how
    /// many went.
    pub async fn prune_keyframes(&self) -> Result<u64> {
        Ok(sqlx::query(
            "DELETE FROM keyframes WHERE NOT EXISTS (SELECT 1 FROM items i WHERE i.path = keyframes.path)",
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// Forget people no item credits any more (Jellyfin's people validation
    /// deletes them). Returns how many went.
    pub async fn prune_uncredited_people(&self) -> Result<u64> {
        Ok(sqlx::query(
            "DELETE FROM names WHERE kind = 'Person' AND NOT EXISTS
               (SELECT 1 FROM item_names n WHERE n.kind = 'Person' AND n.lname = lower(names.name))",
        )
        .execute(&self.pool)
        .await?
        .rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn metadata_values_and_attempts() {
        let db = Db::open_in_memory().await.unwrap();
        let attempt = db
            .subtitle_attempt(JfId::new_random(), "eng")
            .await
            .unwrap();
        assert!(attempt.is_none());
        let id = JfId::new_random();
        db.record_subtitle_attempt(id, "eng", "none").await.unwrap();
        db.record_subtitle_attempt(id, "eng", "downloaded")
            .await
            .unwrap();
        let (_, outcome) = db.subtitle_attempt(id, "eng").await.unwrap().unwrap();
        assert_eq!(outcome, "downloaded");

        // Keyframes only count for the same size and mtime.
        db.store_keyframes("/m/a.mp4", 10, 20, &[0.0, 2.5])
            .await
            .unwrap();
        assert_eq!(
            db.stored_keyframes("/m/a.mp4", 10, 20).await.unwrap(),
            Some(vec![0.0, 2.5])
        );
        assert_eq!(db.stored_keyframes("/m/a.mp4", 11, 20).await.unwrap(), None);
        // No item has that path: pruned.
        assert_eq!(db.prune_keyframes().await.unwrap(), 1);
    }
}
