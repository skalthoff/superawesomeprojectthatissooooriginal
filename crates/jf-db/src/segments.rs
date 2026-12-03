//! Media segments written by the detector, and its bookkeeping.

use jf_core::id::JfId;

use crate::{Db, Result, now};

/// id, path, runtime, media info, analysed, other providers' kinds.
type CandidateRow = (
    String,
    String,
    Option<i64>,
    Option<String>,
    Option<i64>,
    Option<String>,
);

/// An episode as the detector needs it.
#[derive(Debug, Clone)]
pub struct SegmentCandidate {
    pub id: JfId,
    pub path: String,
    pub run_time_ticks: i64,
    /// The stored ffprobe result (for chapters).
    pub media_info: Option<serde_json::Value>,
    /// Whether the detector has seen this version of the file.
    pub analyzed: bool,
    /// Kinds of segment other providers (imports) already gave it.
    pub other_kinds: Vec<String>,
}

impl Db {
    /// Seasons with probed episodes the detector hasn't seen yet, oldest
    /// first, at most `limit`.
    pub async fn seasons_to_analyze(&self, provider: &str, limit: i64) -> Result<Vec<JfId>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT e.season_id FROM items e
             LEFT JOIN segment_analysis a ON a.item_id = e.id
             WHERE e.kind = 'Episode' AND e.season_id IS NOT NULL AND e.path IS NOT NULL
               AND e.media_probed_at IS NOT NULL
               AND e.media_probed_at IS e.file_modified_at
               AND (a.item_id IS NULL OR a.file_stamp IS NOT e.file_modified_at)
               AND NOT EXISTS (SELECT 1 FROM media_segments s
                               WHERE s.item_id = e.id AND s.provider IS NOT ?)
             GROUP BY e.season_id
             ORDER BY MIN(e.created_at)
             LIMIT ?",
        )
        .bind(provider)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().filter_map(|(s,)| s.parse().ok()).collect())
    }

    /// A season's episodes with files, in episode order.
    pub async fn season_candidates(
        &self,
        season: JfId,
        provider: &str,
    ) -> Result<Vec<SegmentCandidate>> {
        let rows: Vec<CandidateRow> = sqlx::query_as(
            "SELECT e.id, e.path, e.run_time_ticks, e.media_info,
                        (a.item_id IS NOT NULL AND a.file_stamp IS e.file_modified_at),
                        (SELECT group_concat(DISTINCT s.kind) FROM media_segments s
                          WHERE s.item_id = e.id AND s.provider IS NOT ?)
                 FROM items e
                 LEFT JOIN segment_analysis a ON a.item_id = e.id
                 WHERE e.kind = 'Episode' AND e.season_id = ? AND e.path IS NOT NULL
                   AND e.media_probed_at IS NOT NULL
                 ORDER BY e.index_number, e.path",
        )
        .bind(provider)
        .bind(season.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, path, rt, mi, analyzed, kinds)| {
                Some(SegmentCandidate {
                    id: id.parse().ok()?,
                    path,
                    run_time_ticks: rt.unwrap_or(0),
                    media_info: mi.and_then(|m| serde_json::from_str(&m).ok()),
                    analyzed: analyzed.unwrap_or(0) == 1,
                    other_kinds: kinds
                        .map(|k| k.split(',').map(str::to_owned).collect())
                        .unwrap_or_default(),
                })
            })
            .collect())
    }

    /// Replace `provider`'s segments of an item and, when `complete`,
    /// record that the detector has seen its current file (an incomplete
    /// analysis is tried again on the next pass).
    pub async fn store_detected_segments(
        &self,
        item: JfId,
        provider: &str,
        segments: &[(String, i64, i64)],
        complete: bool,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM media_segments WHERE item_id = ? AND provider = ?")
            .bind(item.to_n())
            .bind(provider)
            .execute(&mut *tx)
            .await?;
        for (kind, start, end) in segments {
            sqlx::query(
                "INSERT INTO media_segments (id, item_id, kind, start_ticks, end_ticks, provider)
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(JfId::new_random().to_n())
            .bind(item.to_n())
            .bind(kind)
            .bind(start)
            .bind(end)
            .bind(provider)
            .execute(&mut *tx)
            .await?;
        }
        if !complete {
            tx.commit().await?;
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO segment_analysis (item_id, file_stamp, analyzed_at)
             SELECT id, file_modified_at, ? FROM items WHERE id = ?
             ON CONFLICT(item_id) DO UPDATE SET file_stamp = excluded.file_stamp,
                analyzed_at = excluded.analyzed_at",
        )
        .bind(now())
        .bind(item.to_n())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Which of `items` have any segments.
    pub async fn items_with_segments(&self, items: &[JfId]) -> Result<Vec<JfId>> {
        let mut out = Vec::new();
        for chunk in items.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql =
                format!("SELECT DISTINCT item_id FROM media_segments WHERE item_id IN ({marks})");
            let mut q = sqlx::query_as::<_, (String,)>(&sql);
            for id in chunk {
                q = q.bind(id.to_n());
            }
            out.extend(
                q.fetch_all(&self.pool)
                    .await?
                    .into_iter()
                    .filter_map(|(s,)| s.parse::<JfId>().ok()),
            );
        }
        Ok(out)
    }
}
