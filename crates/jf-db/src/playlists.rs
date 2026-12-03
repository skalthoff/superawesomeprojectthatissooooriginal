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

impl Db {
    /// Create a playlist with a given id.
    pub async fn create_playlist_with_id(&self, p: &NewPlaylist) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let created = p.created_at.clone().unwrap_or_else(now);
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, is_folder, created_at, updated_at)
             VALUES (?, 'Playlist', ?, ?, 1, ?, ?)",
        )
        .bind(p.id.to_n())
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
}
