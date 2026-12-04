//! Images of by-name items (people, artists, genres, studios). They have
//! no row in `items`, so they live in `name_images`, keyed by `name_id`.

use std::collections::HashMap;

use jf_core::id::JfId;

use crate::refresh::{ImageRecord, StoredImage};
use crate::{Db, Result};

/// Sources in the order their images come first: picked by a person, next
/// to the media, then anything fetched or imported.
fn source_rank(source: &str) -> u8 {
    match source {
        "user" => 0,
        "local" => 1,
        _ => 2,
    }
}

impl Db {
    /// A by-name item's images, by type and index.
    pub async fn name_images(&self, id: JfId) -> Result<Vec<StoredImage>> {
        Ok(sqlx::query_as(
            "SELECT image_type, idx, path, width, height, blurhash, modified_at, source
             FROM name_images WHERE id = ? ORDER BY image_type, idx",
        )
        .bind(id.to_n())
        .fetch_all(&self.pool)
        .await?)
    }

    /// The primary image of each of `ids` that has one, in one query.
    pub async fn name_primary_images(&self, ids: &[JfId]) -> Result<HashMap<JfId, StoredImage>> {
        let mut out = HashMap::new();
        for chunk in ids.chunks(500) {
            let marks = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT id, image_type, idx, path, width, height, blurhash, modified_at, source
                 FROM name_images WHERE image_type = 'Primary' AND idx = 0 AND id IN ({marks})"
            );
            let mut q = sqlx::query_as::<
                _,
                (
                    String,
                    String,
                    i64,
                    String,
                    Option<i32>,
                    Option<i32>,
                    Option<String>,
                    String,
                    String,
                ),
            >(&sql);
            for id in chunk {
                q = q.bind(id.to_n());
            }
            for (id, image_type, idx, path, width, height, blurhash, modified_at, source) in
                q.fetch_all(&self.pool).await?
            {
                if let Ok(id) = id.parse() {
                    out.insert(
                        id,
                        StoredImage {
                            image_type,
                            idx,
                            path,
                            width,
                            height,
                            blurhash,
                            modified_at,
                            source,
                        },
                    );
                }
            }
        }
        Ok(out)
    }

    /// Replace a by-name item's images from one source, keeping the
    /// others. Within each type, `user` images come first, then `local`,
    /// then the rest, as for items.
    pub async fn put_name_images(
        &self,
        id: JfId,
        source: &str,
        images: &[ImageRecord],
    ) -> Result<()> {
        let mut tx = self.write_tx().await?;
        let others: Vec<StoredImage> = sqlx::query_as(
            "SELECT image_type, idx, path, width, height, blurhash, modified_at, source
             FROM name_images WHERE id = ? AND source != ? ORDER BY image_type, idx",
        )
        .bind(id.to_n())
        .bind(source)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM name_images WHERE id = ?")
            .bind(id.to_n())
            .execute(&mut *tx)
            .await?;
        let mine = images.iter().map(|i| StoredImage {
            image_type: i.image_type.clone(),
            idx: 0,
            path: i.path.clone(),
            width: i.width,
            height: i.height,
            blurhash: i.blurhash.clone(),
            modified_at: i.modified_at.clone(),
            source: source.to_owned(),
        });
        let mut all: Vec<StoredImage> = mine.chain(others).collect();
        all.sort_by_key(|i| source_rank(&i.source));
        let mut next: HashMap<String, i64> = HashMap::new();
        for img in &all {
            let idx = next.entry(img.image_type.clone()).or_insert(0);
            sqlx::query(
                "INSERT INTO name_images
                   (id, image_type, idx, path, width, height, blurhash, modified_at, source)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_n())
            .bind(&img.image_type)
            .bind(*idx)
            .bind(&img.path)
            .bind(img.width)
            .bind(img.height)
            .bind(&img.blurhash)
            .bind(&img.modified_at)
            .bind(&img.source)
            .execute(&mut *tx)
            .await?;
            *idx += 1;
        }
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(t: &str, p: &str) -> ImageRecord {
        ImageRecord {
            image_type: t.into(),
            path: p.into(),
            width: None,
            height: None,
            blurhash: None,
            modified_at: String::new(),
        }
    }

    #[tokio::test]
    async fn user_images_come_first() {
        let db = Db::open_in_memory().await.unwrap();
        let id = JfId::new_random();
        db.put_name_images(id, "imported", &[rec("Primary", "/a.jpg")])
            .await
            .unwrap();
        db.put_name_images(id, "user", &[rec("Primary", "/b.jpg")])
            .await
            .unwrap();
        let imgs = db.name_images(id).await.unwrap();
        assert_eq!(
            imgs.iter()
                .map(|i| (i.idx, i.path.as_str()))
                .collect::<Vec<_>>(),
            [(0, "/b.jpg"), (1, "/a.jpg")]
        );
        let p = db
            .name_primary_images(&[id, JfId::new_random()])
            .await
            .unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[&id].path, "/b.jpg");
    }
}
