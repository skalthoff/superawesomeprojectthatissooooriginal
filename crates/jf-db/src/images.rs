//! Editing an item's images by hand: uploads, deletes and reordering, as
//! Jellyfin Web's image editor does them.
//!
//! Images a person chose are stored with source `user`. They sort ahead of
//! every other source, so a rescan that finds a poster next to the media
//! doesn't push an uploaded one aside.

use jf_core::id::JfId;

use crate::refresh::StoredImage;
use crate::{Db, Result, now};

/// Image types an item has several of; every other type has one.
#[must_use]
pub fn allows_multiple(image_type: &str) -> bool {
    matches!(image_type, "Backdrop" | "Screenshot" | "Chapter")
}

/// A new image for [`Db::add_image`].
#[derive(Debug, Clone)]
pub struct NewImage {
    pub image_type: String,
    pub path: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub source: String,
}

impl Db {
    /// Add an image as Jellyfin's `SaveImage` does: types that allow
    /// several (backdrops, screenshots) get it appended; any other type has
    /// it replace what is there. Returns the images it replaced, so their
    /// files can be removed.
    pub async fn add_image(&self, id: JfId, img: &NewImage) -> Result<Vec<StoredImage>> {
        let mut tx = self.write_tx().await?;
        let mut replaced = Vec::new();
        let idx: i64 = if allows_multiple(&img.image_type) {
            let max: Option<i64> = sqlx::query_scalar(
                "SELECT max(idx) FROM item_images WHERE item_id = ? AND image_type = ?",
            )
            .bind(id.to_n())
            .bind(&img.image_type)
            .fetch_one(&mut *tx)
            .await?;
            max.map_or(0, |m| m + 1)
        } else {
            replaced = sqlx::query_as(
                "SELECT image_type, idx, path, width, height, blurhash, modified_at, source
                 FROM item_images WHERE item_id = ? AND image_type = ? ORDER BY idx",
            )
            .bind(id.to_n())
            .bind(&img.image_type)
            .fetch_all(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM item_images WHERE item_id = ? AND image_type = ?")
                .bind(id.to_n())
                .bind(&img.image_type)
                .execute(&mut *tx)
                .await?;
            0
        };
        sqlx::query(
            "INSERT INTO item_images
               (item_id, image_type, idx, path, width, height, blurhash, modified_at, source)
             VALUES (?, ?, ?, ?, ?, ?, NULL, ?, ?)",
        )
        .bind(id.to_n())
        .bind(&img.image_type)
        .bind(idx)
        .bind(&img.path)
        .bind(img.width)
        .bind(img.height)
        .bind(now())
        .bind(&img.source)
        .execute(&mut *tx)
        .await?;
        touch(&mut tx, id).await?;
        tx.commit().await?;
        Ok(replaced)
    }

    /// Remove one image; the ones after it move up. Returns the removed
    /// image, `None` when there was none at that index.
    pub async fn delete_image(
        &self,
        id: JfId,
        image_type: &str,
        idx: i64,
    ) -> Result<Option<StoredImage>> {
        let mut tx = self.write_tx().await?;
        let found: Option<StoredImage> = sqlx::query_as(
            "SELECT image_type, idx, path, width, height, blurhash, modified_at, source
             FROM item_images WHERE item_id = ? AND image_type = ? AND idx = ?",
        )
        .bind(id.to_n())
        .bind(image_type)
        .bind(idx)
        .fetch_optional(&mut *tx)
        .await?;
        if found.is_none() {
            return Ok(None);
        }
        sqlx::query("DELETE FROM item_images WHERE item_id = ? AND image_type = ? AND idx = ?")
            .bind(id.to_n())
            .bind(image_type)
            .bind(idx)
            .execute(&mut *tx)
            .await?;
        renumber(&mut tx, id, image_type).await?;
        touch(&mut tx, id).await?;
        tx.commit().await?;
        Ok(found)
    }

    /// Swap two images of a type (Jellyfin's `UpdateItemImageIndex`). Does
    /// nothing when either is missing. Returns whether they were swapped.
    pub async fn swap_images(&self, id: JfId, image_type: &str, a: i64, b: i64) -> Result<bool> {
        if a == b {
            return Ok(false);
        }
        let mut tx = self.write_tx().await?;
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_images
             WHERE item_id = ? AND image_type = ? AND idx IN (?, ?)",
        )
        .bind(id.to_n())
        .bind(image_type)
        .bind(a)
        .bind(b)
        .fetch_one(&mut *tx)
        .await?;
        if n != 2 {
            return Ok(false);
        }
        // Through a free index, since (item, type, idx) is the key.
        for (from, to) in [(a, -1), (b, a), (-1, b)] {
            sqlx::query(
                "UPDATE item_images SET idx = ?, modified_at = ?
                 WHERE item_id = ? AND image_type = ? AND idx = ?",
            )
            .bind(to)
            .bind(now())
            .bind(id.to_n())
            .bind(image_type)
            .bind(from)
            .execute(&mut *tx)
            .await?;
        }
        touch(&mut tx, id).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Remove an item's images from these sources (files stay on disk).
    pub async fn drop_images(&self, id: JfId, sources: &[&str]) -> Result<()> {
        let mut tx = self.write_tx().await?;
        let mut q = sqlx::QueryBuilder::new("DELETE FROM item_images WHERE item_id = ");
        q.push_bind(id.to_n()).push(" AND source IN (");
        let mut sep = q.separated(", ");
        for s in sources {
            sep.push_bind(*s);
        }
        q.push(")");
        q.build().execute(&mut *tx).await?;
        let types: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT image_type FROM item_images WHERE item_id = ?")
                .bind(id.to_n())
                .fetch_all(&mut *tx)
                .await?;
        for t in types {
            renumber(&mut tx, id, &t).await?;
        }
        touch(&mut tx, id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Replace an item's provider ids (Jellyfin's Identify does this before
    /// looking the item up again).
    pub async fn set_provider_ids(
        &self,
        id: JfId,
        ids: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        let mut tx = self.write_tx().await?;
        sqlx::query("DELETE FROM item_external_ids WHERE item_id = ?")
            .bind(id.to_n())
            .execute(&mut *tx)
            .await?;
        for (k, v) in ids {
            if v.trim().is_empty() {
                continue;
            }
            sqlx::query(
                "INSERT INTO item_external_ids (item_id, provider, value) VALUES (?, ?, ?)",
            )
            .bind(id.to_n())
            .bind(k)
            .bind(v.trim())
            .execute(&mut *tx)
            .await?;
        }
        let obj: serde_json::Map<String, serde_json::Value> = ids
            .iter()
            .filter(|(_, v)| !v.trim().is_empty())
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.trim().to_owned())))
            .collect();
        sqlx::query(
            "UPDATE items SET metadata = json_set(
                 CASE WHEN json_valid(metadata) THEN metadata ELSE '{}' END,
                 '$.ProviderIds', json(?)), updated_at = ?
             WHERE id = ?",
        )
        .bind(serde_json::Value::Object(obj).to_string())
        .bind(now())
        .bind(id.to_n())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The photo URL a metadata service gave for a person, from any item
    /// that credits them. Names compare with SQLite's `lower()`, as
    /// `item_names.lname` was made with it (ASCII only).
    pub async fn person_image_url(&self, name: &str) -> Result<Option<String>> {
        let url: Option<String> = sqlx::query_scalar(
            "SELECT json_extract(p.value, '$.ImageUrl')
             FROM item_names n JOIN items i ON i.id = n.item_id,
                  json_each(CASE WHEN json_valid(i.metadata) THEN i.metadata ELSE '{}' END, '$.People') p
             WHERE n.kind = 'Person' AND n.lname = lower(?)
               AND lower(json_extract(p.value, '$.Name')) = n.lname
               AND json_extract(p.value, '$.ImageUrl') IS NOT NULL
             LIMIT 1",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?
        .flatten();
        Ok(url)
    }
}

/// Close the gaps in a type's indexes, keeping their order.
async fn renumber(
    tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>,
    id: JfId,
    image_type: &str,
) -> Result<()> {
    let idxs: Vec<i64> = sqlx::query_scalar(
        "SELECT idx FROM item_images WHERE item_id = ? AND image_type = ? ORDER BY idx",
    )
    .bind(id.to_n())
    .bind(image_type)
    .fetch_all(&mut **tx)
    .await?;
    for (want, have) in (0_i64..).zip(idxs) {
        if want != have {
            sqlx::query(
                "UPDATE item_images SET idx = ? WHERE item_id = ? AND image_type = ? AND idx = ?",
            )
            .bind(want)
            .bind(id.to_n())
            .bind(image_type)
            .bind(have)
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}

/// Mark the item changed, so clients see new image tags.
async fn touch(tx: &mut sqlx::Transaction<'static, sqlx::Sqlite>, id: JfId) -> Result<()> {
    sqlx::query("UPDATE items SET updated_at = ? WHERE id = ?")
        .bind(now())
        .bind(id.to_n())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn db_with_item() -> (Db, JfId) {
        let db = Db::open_in_memory().await.unwrap();
        let id = JfId::new_random();
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, metadata, created_at, updated_at)
             VALUES (?, 'Movie', 'M', 'm', '{}', '', '')",
        )
        .bind(id.to_n())
        .execute(&db.pool)
        .await
        .unwrap();
        (db, id)
    }

    fn img(t: &str, path: &str) -> NewImage {
        NewImage {
            image_type: t.into(),
            path: path.into(),
            width: None,
            height: None,
            source: "user".into(),
        }
    }

    #[tokio::test]
    async fn primary_replaces_and_backdrops_append() {
        let (db, id) = db_with_item().await;
        assert!(
            db.add_image(id, &img("Primary", "/a"))
                .await
                .unwrap()
                .is_empty()
        );
        let old = db.add_image(id, &img("Primary", "/b")).await.unwrap();
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].path, "/a");
        db.add_image(id, &img("Backdrop", "/x")).await.unwrap();
        db.add_image(id, &img("Backdrop", "/y")).await.unwrap();
        let all = db.item_images(id).await.unwrap();
        let got: Vec<(&str, i64, &str)> = all
            .iter()
            .map(|i| (i.image_type.as_str(), i.idx, i.path.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Backdrop", 0, "/x"),
                ("Backdrop", 1, "/y"),
                ("Primary", 0, "/b")
            ]
        );
    }

    #[tokio::test]
    async fn delete_renumbers_and_swap_reorders() {
        let (db, id) = db_with_item().await;
        for p in ["/0", "/1", "/2"] {
            db.add_image(id, &img("Backdrop", p)).await.unwrap();
        }
        assert!(db.swap_images(id, "Backdrop", 0, 2).await.unwrap());
        assert!(!db.swap_images(id, "Backdrop", 0, 7).await.unwrap());
        let gone = db.delete_image(id, "Backdrop", 1).await.unwrap().unwrap();
        assert_eq!(gone.path, "/1");
        assert!(db.delete_image(id, "Backdrop", 5).await.unwrap().is_none());
        let paths: Vec<(i64, String)> = db
            .item_images(id)
            .await
            .unwrap()
            .into_iter()
            .map(|i| (i.idx, i.path))
            .collect();
        assert_eq!(paths, vec![(0, "/2".into()), (1, "/0".into())]);
    }
}
