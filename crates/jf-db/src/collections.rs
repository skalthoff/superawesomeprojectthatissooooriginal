//! Collections (Jellyfin "BoxSets"): hand-picked groups of items, such as
//! a film series.
//!
//! Every collection is a `BoxSet` item whose parent and library are the
//! single "Collections" folder, so browsing, images, metadata and access
//! checks treat it like any other item.

use jf_core::id::JfId;
use jf_core::item::sort_name;

use crate::{Db, Result, now};

/// The id of the folder that holds every collection: Jellyfin's
/// `ManualCollectionsFolder` for its default `collections` folder.
#[must_use]
pub fn collections_folder_id() -> JfId {
    JfId::for_item(
        "MediaBrowser.Controller.Entities.ManualCollectionsFolder",
        "collections",
        false,
    )
}

impl Db {
    /// Make sure the "Collections" folder exists.
    async fn ensure_collections_folder(&self) -> Result<JfId> {
        let id = collections_folder_id();
        let ts = now();
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, is_folder, created_at, updated_at)
             VALUES (?, 'CollectionFolder', 'Collections', 'collections', 1, ?, ?)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(id.to_n())
        .bind(&ts)
        .bind(&ts)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Create a collection, or return the existing one with that id.
    /// `id` is the old Jellyfin id when importing; `None` makes a new one.
    pub async fn create_collection(&self, id: Option<JfId>, name: &str) -> Result<JfId> {
        let folder = self.ensure_collections_folder().await?;
        let id = id.unwrap_or_else(JfId::new_random);
        let ts = now();
        sqlx::query(
            "INSERT INTO items (id, kind, parent_id, library_id, name, sort_name, is_folder,
                                created_at, updated_at)
             VALUES (?, 'BoxSet', ?, ?, ?, ?, 1, ?, ?)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(id.to_n())
        .bind(folder.to_n())
        .bind(folder.to_n())
        .bind(name)
        .bind(sort_name(name))
        .bind(&ts)
        .bind(&ts)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Delete a collection (its membership goes with it). Never touches
    /// the members themselves.
    pub async fn delete_collection(&self, collection: JfId) -> Result<()> {
        sqlx::query("DELETE FROM items WHERE id = ? AND kind = 'BoxSet'")
            .bind(collection.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Whether any collection exists.
    pub async fn has_collections(&self) -> Result<bool> {
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM items WHERE kind = 'BoxSet'")
            .fetch_one(&self.pool)
            .await?;
        Ok(n > 0)
    }

    /// Add items to the end of a collection; ones already in it stay put.
    pub async fn add_to_collection(&self, collection: JfId, items: &[JfId]) -> Result<()> {
        let mut tx = self.write_tx().await?;
        let (mut next,): (i64,) = sqlx::query_as(
            "SELECT COALESCE(MAX(sort_order) + 1, 0) FROM collection_items
             WHERE collection_id = ?",
        )
        .bind(collection.to_n())
        .fetch_one(&mut *tx)
        .await?;
        for item in items {
            let r = sqlx::query(
                "INSERT INTO collection_items (collection_id, item_id, sort_order)
                 VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
            )
            .bind(collection.to_n())
            .bind(item.to_n())
            .bind(next)
            .execute(&mut *tx)
            .await?;
            next += i64::try_from(r.rows_affected()).unwrap_or(0);
        }
        sqlx::query("UPDATE items SET updated_at = ? WHERE id = ?")
            .bind(now())
            .bind(collection.to_n())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Take items out of a collection.
    pub async fn remove_from_collection(&self, collection: JfId, items: &[JfId]) -> Result<()> {
        let mut tx = self.write_tx().await?;
        for item in items {
            sqlx::query("DELETE FROM collection_items WHERE collection_id = ? AND item_id = ?")
                .bind(collection.to_n())
                .bind(item.to_n())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// A collection's members, in the order they were added. Includes ids
    /// of items not in any library right now.
    pub async fn collection_members(&self, collection: JfId) -> Result<Vec<JfId>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            "SELECT item_id FROM collection_items WHERE collection_id = ? ORDER BY sort_order",
        )
        .bind(collection.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id,)| id.parse().ok())
            .collect())
    }

    /// How many of a collection's members exist in a library now.
    pub async fn collection_size(&self, collection: JfId) -> Result<u64> {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM collection_items c JOIN items i ON i.id = c.item_id
             WHERE c.collection_id = ?",
        )
        .bind(collection.to_n())
        .fetch_one(&self.pool)
        .await?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    /// The collections an item belongs to.
    pub async fn collections_containing(&self, item: JfId) -> Result<Vec<JfId>> {
        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT collection_id FROM collection_items WHERE item_id = ?")
                .bind(item.to_n())
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().filter_map(|(c,)| c.parse().ok()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn members_keep_order_and_survive_missing_items() {
        let db = Db::open_in_memory().await.unwrap();
        assert!(!db.has_collections().await.unwrap());
        let c = db
            .create_collection(None, "Alien Collection")
            .await
            .unwrap();
        assert!(db.has_collections().await.unwrap());
        let (a, b, gone) = (JfId::new_random(), JfId::new_random(), JfId::new_random());
        db.add_to_collection(c, &[a, gone]).await.unwrap();
        db.add_to_collection(c, &[b, a]).await.unwrap();
        assert_eq!(db.collection_members(c).await.unwrap(), [a, gone, b]);
        db.remove_from_collection(c, &[gone]).await.unwrap();
        assert_eq!(db.collection_members(c).await.unwrap(), [a, b]);
        let item = db.item(c).await.unwrap().unwrap();
        assert_eq!(item.parent_id, Some(collections_folder_id()));
        assert_eq!(item.library_id, Some(collections_folder_id()));
        // Creating again with the same id is a no-op.
        assert_eq!(db.create_collection(Some(c), "x").await.unwrap(), c);
    }
}
