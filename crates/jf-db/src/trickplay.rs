//! Trickplay (seek-bar thumbnail) tile sets and the generator's
//! bookkeeping.

use std::collections::HashMap;

use jf_core::id::JfId;

use crate::{Db, Result, now};

/// One tile set of an item, in Jellyfin's `TrickplayInfo` shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrickplayInfo {
    /// Thumbnail width and height in pixels.
    pub width: i64,
    pub height: i64,
    /// Thumbnails per tile, across and down.
    pub tile_width: i64,
    pub tile_height: i64,
    pub thumbnail_count: i64,
    /// Milliseconds between thumbnails.
    pub interval_ms: i64,
    /// Peak bits per second of the tiles.
    pub bandwidth: i64,
}

/// A video the generator should make thumbnails for.
#[derive(Debug, Clone)]
pub struct TrickplayCandidate {
    pub id: JfId,
    pub path: String,
    pub run_time_ticks: i64,
    /// The stored ffprobe result.
    pub media_info: Option<serde_json::Value>,
    /// An earlier version of the file was handled: tiles on disk are of
    /// that version, not this one.
    pub changed: bool,
}

/// id, path, run time, media info, handled before.
type CandidateRow = (String, String, Option<i64>, Option<String>, i64);

type InfoRow = (String, i64, i64, i64, i64, i64, i64, i64);

fn info((_, width, height, tw, th, count, interval, bw): &InfoRow) -> TrickplayInfo {
    TrickplayInfo {
        width: *width,
        height: *height,
        tile_width: *tw,
        tile_height: *th,
        thumbnail_count: *count,
        interval_ms: *interval,
        bandwidth: *bw,
    }
}

const INFO_COLS: &str =
    "item_id, width, height, tile_width, tile_height, thumbnail_count, interval_ms, bandwidth";

impl Db {
    /// Probed video files the generator hasn't handled at their current
    /// version, newest first, at most `limit`. Extras, disc folders,
    /// videos shorter than `min_ticks` and libraries whose options turn
    /// trickplay off (`EnableTrickplayImageExtraction: false`) are left out.
    pub async fn trickplay_candidates(
        &self,
        min_ticks: i64,
        limit: i64,
    ) -> Result<Vec<TrickplayCandidate>> {
        let rows: Vec<CandidateRow> = sqlx::query_as(
            "SELECT e.id, e.path, e.run_time_ticks, e.media_info, t.item_id IS NOT NULL
             FROM items e
             LEFT JOIN trickplay_status t ON t.item_id = e.id
             WHERE e.kind IN ('Movie', 'Episode', 'MusicVideo', 'Video')
               AND e.path IS NOT NULL AND e.owner_id IS NULL
               AND (e.video_type IS NULL OR e.video_type = 'VideoFile')
               AND e.media_probed_at IS NOT NULL
               AND e.media_probed_at IS e.file_modified_at
               AND e.run_time_ticks >= ?
               AND (t.item_id IS NULL OR t.file_stamp IS NOT e.file_modified_at)
               AND NOT EXISTS (SELECT 1 FROM libraries l WHERE l.id = e.library_id
                   AND json_extract(l.options, '$.EnableTrickplayImageExtraction') = 0)
             ORDER BY e.created_at DESC
             LIMIT ?",
        )
        .bind(min_ticks)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, path, rt, mi, changed)| {
                Some(TrickplayCandidate {
                    id: id.parse().ok()?,
                    path,
                    run_time_ticks: rt.unwrap_or(0),
                    media_info: mi.and_then(|m| serde_json::from_str(&m).ok()),
                    changed: changed == 1,
                })
            })
            .collect())
    }

    /// How many videos are done and how many are still waiting, for the
    /// scheduled task's progress.
    pub async fn trickplay_progress(&self, min_ticks: i64) -> Result<(i64, i64)> {
        let (done, waiting): (i64, i64) = sqlx::query_as(
            "SELECT
               COALESCE(SUM(t.item_id IS NOT NULL AND t.file_stamp IS e.file_modified_at), 0),
               COALESCE(SUM(t.item_id IS NULL OR t.file_stamp IS NOT e.file_modified_at), 0)
             FROM items e
             LEFT JOIN trickplay_status t ON t.item_id = e.id
             WHERE e.kind IN ('Movie', 'Episode', 'MusicVideo', 'Video')
               AND e.path IS NOT NULL AND e.owner_id IS NULL
               AND (e.video_type IS NULL OR e.video_type = 'VideoFile')
               AND e.media_probed_at IS NOT NULL
               AND e.media_probed_at IS e.file_modified_at
               AND e.run_time_ticks >= ?
               AND NOT EXISTS (SELECT 1 FROM libraries l WHERE l.id = e.library_id
                   AND json_extract(l.options, '$.EnableTrickplayImageExtraction') = 0)",
        )
        .bind(min_ticks)
        .fetch_one(&self.pool)
        .await?;
        Ok((done, waiting))
    }

    /// Store an item's tile sets, replacing any it had, and mark its
    /// current file as handled.
    pub async fn save_trickplay(&self, item: JfId, sets: &[TrickplayInfo]) -> Result<()> {
        let mut tx = self.write_tx().await?;
        sqlx::query("DELETE FROM trickplay WHERE item_id = ?")
            .bind(item.to_n())
            .execute(&mut *tx)
            .await?;
        for s in sets {
            sqlx::query(&format!(
                "INSERT INTO trickplay ({INFO_COLS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
            ))
            .bind(item.to_n())
            .bind(s.width)
            .bind(s.height)
            .bind(s.tile_width)
            .bind(s.tile_height)
            .bind(s.thumbnail_count)
            .bind(s.interval_ms)
            .bind(s.bandwidth)
            .execute(&mut *tx)
            .await?;
        }
        mark(&mut tx, item, None).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Record that thumbnails couldn't be made for an item's current file;
    /// it is tried again when the file changes.
    pub async fn trickplay_failed(&self, item: JfId, error: &str) -> Result<()> {
        let mut tx = self.write_tx().await?;
        mark(&mut tx, item, Some(error)).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Forget what the generator did, so every video is looked at again
    /// (the tile sets stay until replaced).
    pub async fn reset_trickplay_status(&self) -> Result<()> {
        sqlx::query("DELETE FROM trickplay_status")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Forget what the generator did for these items, so they are made
    /// again (a refresh's `RegenerateTrickplay`). Their tile sets are
    /// dropped until then.
    pub async fn forget_trickplay(&self, items: &[JfId]) -> Result<()> {
        let mut tx = self.write_tx().await?;
        for id in items {
            for table in ["trickplay_status", "trickplay"] {
                sqlx::query(&format!("DELETE FROM {table} WHERE item_id = ?"))
                    .bind(id.to_n())
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// An item's tile set of one width.
    pub async fn trickplay_info(&self, item: JfId, width: i64) -> Result<Option<TrickplayInfo>> {
        let row: Option<InfoRow> = sqlx::query_as(&format!(
            "SELECT {INFO_COLS} FROM trickplay WHERE item_id = ? AND width = ?"
        ))
        .bind(item.to_n())
        .bind(width)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.as_ref().map(info))
    }

    /// The tile sets of several items, by item.
    pub async fn trickplay_infos(
        &self,
        items: &[JfId],
    ) -> Result<HashMap<JfId, Vec<TrickplayInfo>>> {
        let mut out: HashMap<JfId, Vec<TrickplayInfo>> = HashMap::new();
        for chunk in items.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT {INFO_COLS} FROM trickplay WHERE item_id IN ({marks}) ORDER BY width"
            );
            let mut q = sqlx::query_as::<_, InfoRow>(&sql);
            for id in chunk {
                q = q.bind(id.to_n());
            }
            for row in q.fetch_all(&self.pool).await? {
                if let Ok(id) = row.0.parse::<JfId>() {
                    out.entry(id).or_default().push(info(&row));
                }
            }
        }
        Ok(out)
    }
}

async fn mark(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    item: JfId,
    error: Option<&str>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO trickplay_status (item_id, file_stamp, done_at, error)
         SELECT id, file_modified_at, ?, ? FROM items WHERE id = ?
         ON CONFLICT(item_id) DO UPDATE SET file_stamp = excluded.file_stamp,
            done_at = excluded.done_at, error = excluded.error",
    )
    .bind(now())
    .bind(error)
    .bind(item.to_n())
    .execute(&mut **tx)
    .await?;
    Ok(())
}
