//! Playlists: an item (kind `Playlist`) plus owner, sharing and entries.

use jf_core::id::JfId;
use jf_core::item::sort_name;

use crate::{Db, Result, now};

/// A playlist to create.
#[derive(Debug, Clone, Default)]
pub struct NewPlaylist {
    /// Jellyfin's id for it; importers pass the old server's id.
    pub id: JfId,
    pub name: String,
    pub owner_user_id: Option<JfId>,
    /// `Audio`, `Video` or `None` for mixed.
    pub media_type: Option<String>,
    /// Visible to every user (upstream's `OpenAccess`).
    pub is_public: bool,
    /// Users it is shared with, and whether they may edit it.
    pub shares: Vec<(JfId, bool)>,
    /// RFC 3339; now when `None`.
    pub created_at: Option<String>,
}

/// One entry of a playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPlaylistEntry {
    /// Jellyfin's `PlaylistItemId`.
    pub entry_id: JfId,
    pub item_id: JfId,
    /// The item's path, to find it again if its id changes.
    pub item_path: Option<String>,
}

/// The folder every playlist sits in, Jellyfin's `PlaylistsFolder`.
#[must_use]
pub fn playlists_folder_id() -> JfId {
    JfId::for_item(
        "MediaBrowser.Controller.Playlists.PlaylistsFolder",
        "playlists",
        false,
    )
}

/// A playlist's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaylistInfo {
    pub owner_user_id: Option<JfId>,
    pub media_type: Option<String>,
    pub is_public: bool,
    pub shares: Vec<(JfId, bool)>,
}

impl PlaylistInfo {
    /// Whether `user` may see the playlist.
    #[must_use]
    pub fn can_view(&self, user: JfId) -> bool {
        self.is_public || self.can_edit(user) || self.shares.iter().any(|(u, _)| *u == user)
    }

    /// Whether `user` may change it.
    #[must_use]
    pub fn can_edit(&self, user: JfId) -> bool {
        self.owner_user_id == Some(user) || self.shares.iter().any(|(u, e)| *u == user && *e)
    }
}

impl Db {
    async fn ensure_playlists_folder(&self) -> Result<JfId> {
        let id = playlists_folder_id();
        let ts = now();
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, is_folder, created_at, updated_at)
             VALUES (?, 'Folder', 'Playlists', 'playlists', 1, ?, ?)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(id.to_n())
        .bind(&ts)
        .bind(&ts)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    /// Create a playlist with a given id.
    pub async fn create_playlist_with_id(&self, p: &NewPlaylist) -> Result<()> {
        let folder = self.ensure_playlists_folder().await?;
        let mut tx = self.pool.begin().await?;
        let created = p.created_at.clone().unwrap_or_else(now);
        sqlx::query(
            "INSERT INTO items (id, kind, parent_id, name, sort_name, is_folder, created_at,
                                updated_at)
             VALUES (?, 'Playlist', ?, ?, ?, 1, ?, ?)",
        )
        .bind(p.id.to_n())
        .bind(folder.to_n())
        .bind(&p.name)
        .bind(sort_name(&p.name))
        .bind(&created)
        .bind(&created)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO playlists (id, owner_user_id, media_type, is_public, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(p.id.to_n())
        .bind(p.owner_user_id.map(|u| u.to_n()))
        .bind(&p.media_type)
        .bind(p.is_public)
        .bind(&created)
        .bind(&created)
        .execute(&mut *tx)
        .await?;
        for (user, can_edit) in &p.shares {
            sqlx::query(
                "INSERT OR REPLACE INTO playlist_shares (playlist_id, user_id, can_edit)
                 VALUES (?, ?, ?)",
            )
            .bind(p.id.to_n())
            .bind(user.to_n())
            .bind(can_edit)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Append entries to the end of a playlist.
    pub async fn add_playlist_entries(
        &self,
        playlist_id: JfId,
        entries: &[NewPlaylistEntry],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let (next,): (i64,) = sqlx::query_as(
            "SELECT COALESCE(MAX(position) + 1, 0) FROM playlist_items WHERE playlist_id = ?",
        )
        .bind(playlist_id.to_n())
        .fetch_one(&mut *tx)
        .await?;
        for (i, e) in entries.iter().enumerate() {
            sqlx::query(
                "INSERT INTO playlist_items (playlist_id, entry_id, position, item_id, item_path)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(playlist_id.to_n())
            .bind(e.entry_id.to_n())
            .bind(next + i64::try_from(i).unwrap_or(i64::MAX))
            .bind(e.item_id.to_n())
            .bind(&e.item_path)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE playlists SET updated_at = ? WHERE id = ?")
            .bind(now())
            .bind(playlist_id.to_n())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A playlist's entries in order: `(entry_id, item_id)`.
    pub async fn playlist_entries(&self, playlist_id: JfId) -> Result<Vec<(JfId, JfId)>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT entry_id, item_id FROM playlist_items WHERE playlist_id = ? ORDER BY position",
        )
        .bind(playlist_id.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(e, i)| Some((e.parse().ok()?, i.parse().ok()?)))
            .collect())
    }

    /// A playlist's owner and the users it is shared with (and whether
    /// they may edit).
    pub async fn playlist_access(
        &self,
        playlist_id: JfId,
    ) -> Result<(Option<JfId>, Vec<(JfId, bool)>)> {
        let owner: Option<(Option<String>,)> =
            sqlx::query_as("SELECT owner_user_id FROM playlists WHERE id = ?")
                .bind(playlist_id.to_n())
                .fetch_optional(&self.pool)
                .await?;
        let shares: Vec<(String, bool)> = sqlx::query_as(
            "SELECT user_id, can_edit FROM playlist_shares WHERE playlist_id = ? ORDER BY user_id",
        )
        .bind(playlist_id.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok((
            owner.and_then(|(o,)| o?.parse().ok()),
            shares
                .into_iter()
                .filter_map(|(u, e)| Some((u.parse().ok()?, e)))
                .collect(),
        ))
    }

    /// A playlist's settings, or `None` if there is no such playlist.
    pub async fn playlist_info(&self, playlist_id: JfId) -> Result<Option<PlaylistInfo>> {
        let row: Option<(Option<String>, Option<String>, bool)> = sqlx::query_as(
            "SELECT owner_user_id, media_type, is_public FROM playlists WHERE id = ?",
        )
        .bind(playlist_id.to_n())
        .fetch_optional(&self.pool)
        .await?;
        let Some((owner, media_type, is_public)) = row else {
            return Ok(None);
        };
        let (_, shares) = self.playlist_access(playlist_id).await?;
        Ok(Some(PlaylistInfo {
            owner_user_id: owner.and_then(|o| o.parse().ok()),
            media_type,
            is_public,
            shares,
        }))
    }

    /// Change a playlist's name, visibility or shares (`None` keeps).
    pub async fn update_playlist(
        &self,
        playlist_id: JfId,
        name: Option<&str>,
        is_public: Option<bool>,
        shares: Option<&[(JfId, bool)]>,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let ts = now();
        if let Some(n) = name {
            sqlx::query("UPDATE items SET name = ?, sort_name = ?, updated_at = ? WHERE id = ?")
                .bind(n)
                .bind(sort_name(n))
                .bind(&ts)
                .bind(playlist_id.to_n())
                .execute(&mut *tx)
                .await?;
        }
        if let Some(p) = is_public {
            sqlx::query("UPDATE playlists SET is_public = ? WHERE id = ?")
                .bind(p)
                .bind(playlist_id.to_n())
                .execute(&mut *tx)
                .await?;
        }
        if let Some(shares) = shares {
            sqlx::query("DELETE FROM playlist_shares WHERE playlist_id = ?")
                .bind(playlist_id.to_n())
                .execute(&mut *tx)
                .await?;
            for (u, e) in shares {
                sqlx::query(
                    "INSERT OR REPLACE INTO playlist_shares (playlist_id, user_id, can_edit)
                     VALUES (?, ?, ?)",
                )
                .bind(playlist_id.to_n())
                .bind(u.to_n())
                .bind(e)
                .execute(&mut *tx)
                .await?;
            }
        }
        sqlx::query("UPDATE playlists SET updated_at = ? WHERE id = ?")
            .bind(&ts)
            .bind(playlist_id.to_n())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Delete a playlist and its entries.
    pub async fn delete_playlist(&self, playlist_id: JfId) -> Result<()> {
        sqlx::query("DELETE FROM items WHERE id = ? AND kind = 'Playlist'")
            .bind(playlist_id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Remove entries by id.
    pub async fn remove_playlist_entries(&self, playlist_id: JfId, entries: &[JfId]) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        for e in entries {
            sqlx::query("DELETE FROM playlist_items WHERE playlist_id = ? AND entry_id = ?")
                .bind(playlist_id.to_n())
                .bind(e.to_n())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        let order: Vec<JfId> = self
            .playlist_entries(playlist_id)
            .await?
            .into_iter()
            .map(|(e, _)| e)
            .collect();
        self.set_playlist_order(playlist_id, &order).await
    }

    /// Put the entries in this order; entries not named keep their
    /// relative order after the named ones.
    pub async fn set_playlist_order(&self, playlist_id: JfId, order: &[JfId]) -> Result<()> {
        let current = self.playlist_entries(playlist_id).await?;
        let mut all: Vec<JfId> = order
            .iter()
            .copied()
            .filter(|e| current.iter().any(|(c, _)| c == e))
            .collect();
        all.extend(
            current
                .iter()
                .map(|(e, _)| *e)
                .filter(|e| !order.contains(e)),
        );
        let mut tx = self.pool.begin().await?;
        for (i, e) in all.iter().enumerate() {
            sqlx::query(
                "UPDATE playlist_items SET position = ? WHERE playlist_id = ? AND entry_id = ?",
            )
            .bind(i64::try_from(i).unwrap_or(i64::MAX))
            .bind(playlist_id.to_n())
            .bind(e.to_n())
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE playlists SET updated_at = ? WHERE id = ?")
            .bind(now())
            .bind(playlist_id.to_n())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Point entries whose item went away at the item now at their path.
    pub async fn relink_playlist_entries(&self) -> Result<u64> {
        let r = sqlx::query(
            "UPDATE playlist_items SET item_id = (SELECT i.id FROM items i WHERE i.path = item_path)
             WHERE item_path IS NOT NULL
               AND NOT EXISTS (SELECT 1 FROM items i WHERE i.id = playlist_items.item_id)
               AND EXISTS (SELECT 1 FROM items i WHERE i.path = playlist_items.item_path)",
        )
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }
}
