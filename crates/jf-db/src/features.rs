//! Computed per-item features (`item_features`): audio embeddings and
//! style activations from the audio analysis task.

use jf_core::id::JfId;

use crate::{Db, Result, now};

/// A track to analyse.
#[derive(Debug, Clone)]
pub struct EmbedTarget {
    pub id: JfId,
    pub path: String,
    pub run_time_ticks: Option<i64>,
    /// The file's genre tags, to check the model's style guesses against.
    pub genres: Vec<String>,
}

impl Db {
    /// Tracks with no `embedding` row yet (a failed file has one with no
    /// vector), ids after `after`, in id order, at most `limit`.
    pub async fn tracks_needing_embedding(
        &self,
        after: Option<JfId>,
        limit: i64,
    ) -> Result<Vec<EmbedTarget>> {
        let rows: Vec<(String, String, Option<i64>, Option<String>)> = sqlx::query_as(
            "SELECT i.id, i.path, i.run_time_ticks, json_extract(i.metadata, '$.Genres')
             FROM items i
             WHERE i.kind = 'Audio' AND i.path IS NOT NULL AND i.id > ?
               AND NOT EXISTS (SELECT 1 FROM item_features f
                               WHERE f.item_id = i.id AND f.feature = 'embedding')
             ORDER BY i.id LIMIT ?",
        )
        .bind(after.map(|a| a.to_n()).unwrap_or_default())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, path, rt, genres)| {
                let genres = genres
                    .and_then(|g| serde_json::from_str::<Vec<String>>(&g).ok())
                    .unwrap_or_default();
                Some(EmbedTarget {
                    id: id.parse().ok()?,
                    path,
                    run_time_ticks: rt,
                    genres,
                })
            })
            .collect())
    }

    /// How many tracks have an embedding, and how many tracks there are.
    pub async fn embedding_coverage(&self) -> Result<(i64, i64)> {
        Ok(sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM item_features
                     WHERE feature = 'embedding' AND vector IS NOT NULL),
                    (SELECT COUNT(*) FROM items WHERE kind = 'Audio')",
        )
        .fetch_one(&self.pool)
        .await?)
    }

    /// Store a vector feature (little-endian f32), or `None` to record that
    /// the item couldn't be analysed so it isn't retried.
    pub async fn set_item_vector(
        &self,
        item: JfId,
        feature: &str,
        vector: Option<&[f32]>,
        model: &str,
    ) -> Result<()> {
        let bytes: Option<Vec<u8>> =
            vector.map(|v| v.iter().flat_map(|x| x.to_le_bytes()).collect());
        sqlx::query(
            "INSERT INTO item_features (item_id, feature, value, vector, model, computed_at)
             VALUES (?, ?, NULL, ?, ?, ?)
             ON CONFLICT (item_id, feature) DO UPDATE SET
                vector = excluded.vector, model = excluded.model,
                computed_at = excluded.computed_at",
        )
        .bind(item.to_n())
        .bind(feature)
        .bind(bytes)
        .bind(model)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn embeddings_round_trip_and_failed_tracks_are_not_retried() {
        let db = Db::open_in_memory().await.unwrap();
        let lib = db
            .create_library("Music", Some("music"), &["/m".to_owned()], &json!({}))
            .await
            .unwrap();
        let mut ids = Vec::new();
        for n in 0..3 {
            let id = JfId::new_random();
            sqlx::query(
                "INSERT INTO items (id, kind, name, sort_name, library_id, path, metadata,
                                    created_at, updated_at)
                 VALUES (?, 'Audio', ?, ?, ?, ?, ?, '2026-01-01', '2026-01-01')",
            )
            .bind(id.to_n())
            .bind(format!("t{n}"))
            .bind(format!("t{n}"))
            .bind(lib.id.to_n())
            .bind(format!("/m/{n}.flac"))
            .bind(json!({"Genres": ["Jazz"]}).to_string())
            .execute(&db.pool)
            .await
            .unwrap();
            ids.push(id);
        }
        ids.sort();
        let todo = db.tracks_needing_embedding(None, 10).await.unwrap();
        assert_eq!(todo.len(), 3);
        assert_eq!(todo[0].genres, ["Jazz"]);
        db.set_item_vector(ids[0], "embedding", Some(&[1.0, -2.5]), "m")
            .await
            .unwrap();
        db.set_item_vector(ids[1], "embedding", None, "failed")
            .await
            .unwrap();
        assert_eq!(
            db.tracks_needing_embedding(None, 10).await.unwrap().len(),
            1
        );
        assert_eq!(db.embedding_coverage().await.unwrap(), (1, 3));
        let stored = db.rec_embeddings(|v| v).await.unwrap();
        assert_eq!(stored, vec![(ids[0], vec![1.0, -2.5])]);
    }
}
