//! Which playlist holds each generated personal mix (My Mix, Daily
//! Discovery, New Arrivals) for each user.

use jf_core::id::JfId;

use crate::{Db, Result, now};

/// A generated playlist's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedPlaylist {
    pub slot: String,
    pub playlist_id: JfId,
    /// The name last given to it.
    pub last_name: String,
    /// The user deleted it; it isn't made again.
    pub dismissed: bool,
    /// The playlist's name now, `None` if it no longer exists.
    pub current_name: Option<String>,
}

impl Db {
    /// A user's generated playlists, with each one's current name.
    pub async fn generated_playlists(&self, user: JfId) -> Result<Vec<GeneratedPlaylist>> {
        let rows: Vec<(String, String, String, bool, Option<String>)> = sqlx::query_as(
            "SELECT g.slot, g.playlist_id, g.last_name, g.dismissed, i.name
             FROM generated_playlists g
             LEFT JOIN items i ON i.id = g.playlist_id AND i.kind = 'Playlist'
             WHERE g.user_id = ?
             ORDER BY g.slot",
        )
        .bind(user.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(slot, p, last_name, dismissed, current_name)| {
                Some(GeneratedPlaylist {
                    slot,
                    playlist_id: p.parse().ok()?,
                    last_name,
                    dismissed,
                    current_name,
                })
            })
            .collect())
    }

    /// Record which playlist holds a user's mix and the name it was given.
    pub async fn set_generated_playlist(
        &self,
        user: JfId,
        slot: &str,
        playlist_id: JfId,
        name: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO generated_playlists (user_id, slot, playlist_id, last_name, dismissed,
                                              updated_at)
             VALUES (?, ?, ?, ?, 0, ?)
             ON CONFLICT (user_id, slot) DO UPDATE SET
                playlist_id = excluded.playlist_id, last_name = excluded.last_name,
                dismissed = 0, updated_at = excluded.updated_at",
        )
        .bind(user.to_n())
        .bind(slot)
        .bind(playlist_id.to_n())
        .bind(name)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// The user deleted this mix's playlist: don't make it again.
    pub async fn dismiss_generated_playlist(&self, user: JfId, slot: &str) -> Result<()> {
        sqlx::query(
            "UPDATE generated_playlists SET dismissed = 1, updated_at = ?
             WHERE user_id = ? AND slot = ?",
        )
        .bind(now())
        .bind(user.to_n())
        .bind(slot)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Replace every entry of a playlist with these items, in order, each
    /// under a new entry id.
    pub async fn replace_playlist_items(&self, playlist_id: JfId, items: &[JfId]) -> Result<()> {
        let mut tx = self.write_tx().await?;
        sqlx::query("DELETE FROM playlist_items WHERE playlist_id = ?")
            .bind(playlist_id.to_n())
            .execute(&mut *tx)
            .await?;
        for (i, item) in items.iter().enumerate() {
            sqlx::query(
                "INSERT INTO playlist_items (playlist_id, entry_id, position, item_id, item_path)
                 VALUES (?, ?, ?, ?, (SELECT path FROM items WHERE id = ?))",
            )
            .bind(playlist_id.to_n())
            .bind(JfId::new_random().to_n())
            .bind(i64::try_from(i).unwrap_or(i64::MAX))
            .bind(item.to_n())
            .bind(item.to_n())
            .execute(&mut *tx)
            .await?;
        }
        let ts = now();
        sqlx::query("UPDATE playlists SET updated_at = ? WHERE id = ?")
            .bind(&ts)
            .bind(playlist_id.to_n())
            .execute(&mut *tx)
            .await?;
        // Clients sort playlists by date modified and cache by it.
        sqlx::query("UPDATE items SET updated_at = ? WHERE id = ?")
            .bind(&ts)
            .bind(playlist_id.to_n())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }
}
