//! Music: storing what audio tags say, artist and genre links, album
//! roll-ups, lyrics files and embedded cover art.

use std::collections::HashMap;

use jf_core::id::JfId;
use jf_core::item::{ItemKind, sort_name};
use jf_core::media::MediaInfo;
use sqlx::FromRow;

use crate::{Db, Result, now};

/// A track whose tags need reading: new, or changed since last read.
#[derive(Debug, Clone)]
pub struct TagTarget {
    pub id: JfId,
    pub path: String,
    pub file_modified_at: Option<String>,
}

/// How an item is linked to an artist or genre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkType {
    Artist,
    AlbumArtist,
    Genre,
}

impl LinkType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Artist => "Artist",
            Self::AlbumArtist => "AlbumArtist",
            Self::Genre => "Genre",
        }
    }

    /// The kind of item the link points at.
    #[must_use]
    pub const fn target_kind(self) -> ItemKind {
        match self {
            Self::Artist | Self::AlbumArtist => ItemKind::MusicArtist,
            Self::Genre => ItemKind::MusicGenre,
        }
    }
}

/// One artist or genre of an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub link_type: LinkType,
    /// The name as tagged.
    pub name: String,
    /// The artist folder with that name, or the by-name item.
    pub target_id: JfId,
}

/// What a track's tags say, ready to store. Names already split.
#[derive(Debug, Clone, Default)]
pub struct TrackUpdate {
    pub title: Option<String>,
    pub album: Option<String>,
    pub artists: Vec<String>,
    pub album_artists: Vec<String>,
    pub composers: Vec<String>,
    pub genres: Vec<String>,
    pub track_number: Option<i32>,
    pub disc_number: Option<i32>,
    pub year: Option<i32>,
    pub premiere_date: Option<chrono::NaiveDate>,
    pub provider_ids: Vec<(String, String)>,
    pub normalization_gain: Option<f32>,
    pub has_embedded_lyrics: bool,
    pub media: MediaInfo,
    pub links: Vec<Link>,
}

/// The result of reading one track's tags.
#[derive(Debug, Clone)]
pub struct TrackTagResult {
    pub id: JfId,
    /// The file modification time the tags were read at.
    pub read_at: Option<String>,
    /// `None` when the file could not be read; ffprobe gets a go instead.
    pub update: Option<TrackUpdate>,
}

/// A track as an album roll-up needs it.
#[derive(Debug, Clone)]
pub struct AlbumTrackRow {
    pub metadata: serde_json::Value,
    pub production_year: Option<i32>,
    pub premiere_date: Option<chrono::NaiveDate>,
    pub run_time_ticks: Option<i64>,
    pub provider_ids: Vec<(String, String)>,
}

/// What an album takes from its tracks, ready to store.
#[derive(Debug, Clone, Default)]
pub struct AlbumUpdate {
    pub name: Option<String>,
    pub artists: Vec<String>,
    pub album_artists: Vec<String>,
    pub genres: Vec<String>,
    pub year: Option<i32>,
    pub premiere_date: Option<chrono::NaiveDate>,
    pub run_time_ticks: Option<i64>,
    pub provider_ids: Vec<(String, String)>,
    pub links: Vec<Link>,
}

/// An album without cover art next to it, and the track to look in.
#[derive(Debug, Clone)]
pub struct ArtTarget {
    pub album_id: JfId,
    pub track_path: String,
    /// What `embedded_art_from` must be set to once looked at.
    pub stamp: String,
}

/// A track and the lyrics file last found for it.
#[derive(Debug, Clone, FromRow)]
pub struct LyricRow {
    pub id: String,
    pub path: String,
    pub lyric_path: Option<String>,
}

fn locked_set(locked: Option<&str>) -> Vec<String> {
    locked
        .and_then(|l| serde_json::from_str(l).ok())
        .unwrap_or_default()
}

fn is_locked(locked: &[String], field: &str) -> bool {
    locked
        .iter()
        .any(|l| l.eq_ignore_ascii_case(field) || l.eq_ignore_ascii_case("All"))
}

fn strings(v: &[String]) -> serde_json::Value {
    serde_json::Value::Array(v.iter().cloned().map(Into::into).collect())
}

type Tx<'a> = sqlx::Transaction<'a, sqlx::Sqlite>;

/// id, metadata, production_year, premiere_date, run_time_ticks.
type AlbumTrackSqlRow = (
    String,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<i64>,
);

/// Replace an item's links, creating by-name artist and genre items that
/// don't exist yet.
async fn write_links(tx: &mut Tx<'_>, id: &str, links: &[Link], ts: &str) -> Result<()> {
    sqlx::query("DELETE FROM item_links WHERE item_id = ?")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    let mut positions: HashMap<LinkType, i64> = HashMap::new();
    for l in links {
        let target = l.target_id.to_n();
        sqlx::query(
            "INSERT OR IGNORE INTO items (id, kind, name, sort_name, is_folder, created_at, updated_at)
             VALUES (?, ?, ?, ?, 0, ?, ?)",
        )
        .bind(&target)
        .bind(l.link_type.target_kind().as_str())
        .bind(&l.name)
        .bind(sort_name(&l.name))
        .bind(ts)
        .bind(ts)
        .execute(&mut **tx)
        .await?;
        let pos = positions.entry(l.link_type).or_insert(0);
        sqlx::query(
            "INSERT OR IGNORE INTO item_links (item_id, link_type, position, target_id, name)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(l.link_type.as_str())
        .bind(*pos)
        .bind(&target)
        .bind(&l.name)
        .execute(&mut **tx)
        .await?;
        *pos += 1;
    }
    Ok(())
}

/// Replace the tag-owned ids of an item (MusicBrainz, ISRC, barcode),
/// leaving other providers.
async fn write_musicbrainz_ids(tx: &mut Tx<'_>, id: &str, ids: &[(String, String)]) -> Result<()> {
    sqlx::query(
        "DELETE FROM item_external_ids WHERE item_id = ?
           AND (provider LIKE 'MusicBrainz%' OR provider IN ('Isrc', 'Barcode'))",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    for (provider, value) in ids {
        sqlx::query(
            "INSERT INTO item_external_ids (item_id, provider, value) VALUES (?, ?, ?)
             ON CONFLICT(item_id, provider) DO UPDATE SET value = excluded.value",
        )
        .bind(id)
        .bind(provider)
        .bind(value)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Provider ids that come from a track's own tags and are replaced on
/// every tag read: MusicBrainz ids, the ISRC and the release barcode.
fn is_tag_provider(provider: &str) -> bool {
    provider.starts_with("MusicBrainz") || provider == "Isrc" || provider == "Barcode"
}

fn merge_provider_ids(
    meta: &mut serde_json::Map<String, serde_json::Value>,
    ids: &[(String, String)],
) {
    let obj = meta
        .entry("ProviderIds")
        .or_insert_with(|| serde_json::json!({}));
    if let Some(obj) = obj.as_object_mut() {
        obj.retain(|k, _| !is_tag_provider(k));
        for (k, v) in ids {
            obj.insert(k.clone(), v.clone().into());
        }
    }
}

impl Db {
    /// Tracks of a library whose tags were never read, or whose file
    /// changed since, in path order (which keeps disk reads close).
    pub async fn tag_targets(&self, library_id: JfId) -> Result<Vec<TagTarget>> {
        let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT id, path, file_modified_at FROM items
             WHERE library_id = ? AND kind = 'Audio' AND path IS NOT NULL
               AND (tags_read_at IS NULL OR tags_read_at IS NOT file_modified_at)
             ORDER BY path",
        )
        .bind(library_id.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, path, m)| {
                Some(TagTarget {
                    id: id.parse().ok()?,
                    path,
                    file_modified_at: m,
                })
            })
            .collect())
    }

    /// Store a batch of tag reads in one transaction. Tracks that could
    /// not be read are marked so they are tried again only when the file
    /// changes; the probe pass then runs ffprobe on them.
    pub async fn apply_track_tags(&self, batch: &[TrackTagResult]) -> Result<()> {
        let mut tx = self.write_tx().await?;
        let ts = now();
        for r in batch {
            let id = r.id.to_n();
            let Some(u) = &r.update else {
                sqlx::query("UPDATE items SET tags_read_at = ? WHERE id = ?")
                    .bind(r.read_at.as_deref().unwrap_or("failed"))
                    .bind(&id)
                    .execute(&mut *tx)
                    .await?;
                continue;
            };
            let row: Option<(Option<String>, Option<String>)> =
                sqlx::query_as("SELECT metadata, locked_fields FROM items WHERE id = ?")
                    .bind(&id)
                    .fetch_optional(&mut *tx)
                    .await?;
            let Some((metadata, locked)) = row else {
                continue;
            };
            let locked = locked_set(locked.as_deref());
            let mut meta: serde_json::Map<String, serde_json::Value> = metadata
                .and_then(|m| serde_json::from_str(&m).ok())
                .unwrap_or_default();
            let mut set = |k: &str, v: serde_json::Value| {
                if !is_locked(&locked, k) {
                    meta.insert(k.to_owned(), v);
                }
            };
            set(
                "Album",
                u.album.clone().map_or(serde_json::Value::Null, Into::into),
            );
            set("Artists", strings(&u.artists));
            set("AlbumArtists", strings(&u.album_artists));
            set("Composers", strings(&u.composers));
            set("Genres", strings(&u.genres));
            set(
                "NormalizationGain",
                u.normalization_gain
                    .map_or(serde_json::Value::Null, Into::into),
            );
            set("HasEmbeddedLyrics", u.has_embedded_lyrics.into());
            merge_provider_ids(&mut meta, &u.provider_ids);
            let name = u.title.as_ref().filter(|_| !is_locked(&locked, "Name"));
            let keep_dates = is_locked(&locked, "ProductionYear");
            let keep_numbers = is_locked(&locked, "IndexNumber");
            let keep_runtime = is_locked(&locked, "Runtime");
            let media_json = serde_json::to_string(&u.media)?;
            sqlx::query(
                "UPDATE items SET
                    name = COALESCE(?, name),
                    sort_name = COALESCE(?, sort_name),
                    index_number = CASE WHEN ? THEN index_number ELSE ? END,
                    parent_index_number = CASE WHEN ? THEN parent_index_number ELSE ? END,
                    production_year = CASE WHEN ? THEN production_year ELSE ? END,
                    premiere_date = CASE WHEN ? THEN premiere_date ELSE ? END,
                    run_time_ticks = CASE WHEN ? THEN run_time_ticks ELSE ? END,
                    container = COALESCE(?, container),
                    metadata = ?,
                    media_info = ?,
                    media_probed_at = ?,
                    tags_read_at = ?,
                    metadata_refreshed_at = ?,
                    updated_at = ?
                 WHERE id = ?",
            )
            .bind(name)
            .bind(name.map(|n| sort_name(n)))
            .bind(keep_numbers)
            .bind(u.track_number)
            .bind(keep_numbers)
            .bind(u.disc_number)
            .bind(keep_dates)
            .bind(u.year)
            .bind(keep_dates)
            .bind(u.premiere_date.map(|d| d.to_string()))
            .bind(keep_runtime)
            .bind(u.media.run_time_ticks)
            .bind(&u.media.container)
            .bind(serde_json::Value::Object(meta).to_string())
            .bind(media_json)
            .bind(r.read_at.as_deref())
            .bind(r.read_at.as_deref().unwrap_or("unknown"))
            .bind(&ts)
            .bind(&ts)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
            write_musicbrainz_ids(&mut tx, &id, &u.provider_ids).await?;
            if !is_locked(&locked, "Genres") || !is_locked(&locked, "Cast") {
                write_links(&mut tx, &id, &u.links, &ts).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// Albums of a library whose tracks changed since they were last
    /// rolled up, with the fingerprint to store once they are: track
    /// count, newest tag read and total runtime.
    pub async fn albums_needing_rollup(&self, library_id: JfId) -> Result<Vec<(JfId, String)>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT a.id,
                    COUNT(t.id) || ':' || COALESCE(MAX(t.tags_read_at), '') || ':'
                      || COALESCE(SUM(t.run_time_ticks), 0) || ':'
                      -- Which tracks, and each one's tag revision: a track
                      -- swapped for another, or re-read with an older date,
                      -- changes these sums even when count and latest date
                      -- stay the same.
                      || COALESCE(SUM(t.rowid), 0) || ':'
                      || COALESCE(SUM(CAST((julianday(t.tags_read_at) - 2440587.5)
                                           * 86400000000 AS INTEGER)), 0) AS fp
             FROM items a LEFT JOIN items t ON t.album_id = a.id AND t.kind = 'Audio'
             WHERE a.library_id = ? AND a.kind = 'MusicAlbum'
             GROUP BY a.id
             HAVING a.tags_read_at IS NOT fp",
        )
        .bind(library_id.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, fp)| Some((id.parse().ok()?, fp)))
            .collect())
    }

    /// An album's tracks in disc and track order.
    pub async fn album_tracks(&self, album_id: JfId) -> Result<Vec<AlbumTrackRow>> {
        let rows: Vec<AlbumTrackSqlRow> = sqlx::query_as(
            "SELECT id, metadata, production_year, premiere_date, run_time_ticks
                 FROM items WHERE album_id = ? AND kind = 'Audio'
                 ORDER BY parent_index_number IS NULL, parent_index_number,
                          index_number IS NULL, index_number, sort_name",
        )
        .bind(album_id.to_n())
        .fetch_all(&self.pool)
        .await?;
        let ids: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT e.item_id, e.provider, e.value FROM item_external_ids e
             JOIN items t ON t.id = e.item_id
             WHERE t.album_id = ? AND t.kind = 'Audio'",
        )
        .bind(album_id.to_n())
        .fetch_all(&self.pool)
        .await?;
        let mut by_item: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for (item, p, v) in ids {
            by_item.entry(item).or_default().push((p, v));
        }
        Ok(rows
            .into_iter()
            .map(|(id, metadata, year, date, ticks)| AlbumTrackRow {
                metadata: metadata
                    .and_then(|m| serde_json::from_str(&m).ok())
                    .unwrap_or(serde_json::Value::Null),
                production_year: year.and_then(|y| i32::try_from(y).ok()),
                premiere_date: date.and_then(|d| d.get(..10).and_then(|d| d.parse().ok())),
                run_time_ticks: ticks,
                provider_ids: by_item.remove(&id).unwrap_or_default(),
            })
            .collect())
    }

    /// Store an album roll-up and the fingerprint it was made from.
    pub async fn apply_album_rollup(
        &self,
        album_id: JfId,
        u: &AlbumUpdate,
        fingerprint: &str,
    ) -> Result<()> {
        let mut tx = self.write_tx().await?;
        let id = album_id.to_n();
        let row: Option<(Option<String>, Option<String>)> =
            sqlx::query_as("SELECT metadata, locked_fields FROM items WHERE id = ?")
                .bind(&id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((metadata, locked)) = row else {
            return Ok(());
        };
        let locked = locked_set(locked.as_deref());
        let mut meta: serde_json::Map<String, serde_json::Value> = metadata
            .and_then(|m| serde_json::from_str(&m).ok())
            .unwrap_or_default();
        let had_genres = meta.contains_key("Genres");
        let mut set = |k: &str, v: serde_json::Value| {
            if !is_locked(&locked, k) {
                meta.insert(k.to_owned(), v);
            }
        };
        set("Artists", strings(&u.artists));
        set("AlbumArtists", strings(&u.album_artists));
        // Genres a metadata provider gave the album stay when no track
        // has any.
        if !u.genres.is_empty() || !had_genres {
            set("Genres", strings(&u.genres));
        }
        merge_provider_ids(&mut meta, &u.provider_ids);
        let name = u.name.as_ref().filter(|_| !is_locked(&locked, "Name"));
        let keep_dates = is_locked(&locked, "ProductionYear");
        sqlx::query(
            "UPDATE items SET
                name = COALESCE(?, name),
                sort_name = COALESCE(?, sort_name),
                production_year = CASE WHEN ? THEN production_year ELSE ? END,
                premiere_date = CASE WHEN ? THEN premiere_date ELSE ? END,
                run_time_ticks = ?,
                metadata = ?,
                tags_read_at = ?,
                metadata_refreshed_at = ?,
                updated_at = ?
             WHERE id = ?",
        )
        .bind(name)
        .bind(name.map(|n| sort_name(n)))
        .bind(keep_dates)
        .bind(u.year)
        .bind(keep_dates)
        .bind(u.premiere_date.map(|d| d.to_string()))
        .bind(u.run_time_ticks)
        .bind(serde_json::Value::Object(meta).to_string())
        .bind(fingerprint)
        .bind(now())
        .bind(now())
        .bind(&id)
        .execute(&mut *tx)
        .await?;
        write_musicbrainz_ids(&mut tx, &id, &u.provider_ids).await?;
        write_links(&mut tx, &id, &u.links, &now()).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Artist folders in all libraries, by lowercased name: tags naming
    /// one of them link to the folder rather than a by-name artist.
    pub async fn folder_artists(&self) -> Result<HashMap<String, JfId>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, name FROM items
             WHERE kind = 'MusicArtist' AND library_id IS NOT NULL
             ORDER BY created_at, id",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = HashMap::new();
        for (id, name) in rows {
            if let Ok(id) = id.parse() {
                out.entry(name.trim().to_lowercase()).or_insert(id);
            }
        }
        Ok(out)
    }

    /// Re-point artist links after artist folders came or went: links to
    /// a by-name artist that now has a folder move to the folder, and
    /// links to an item that no longer exists move to `fallback(name)`.
    /// Returns how many links moved.
    pub async fn relink_artists(
        &self,
        folders: &HashMap<String, JfId>,
        by_name: impl Fn(&str) -> JfId,
    ) -> Result<u64> {
        let mut tx = self.write_tx().await?;
        let mut moved = 0;
        for (key, folder) in folders {
            let r = sqlx::query(
                "UPDATE item_links SET target_id = ?
                 WHERE target_id = ? AND link_type IN ('Artist', 'AlbumArtist')",
            )
            .bind(folder.to_n())
            .bind(by_name(key).to_n())
            .execute(&mut *tx)
            .await?;
            moved += r.rows_affected();
        }
        let dangling: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT DISTINCT l.target_id, l.name, l.link_type FROM item_links l
             LEFT JOIN items i ON i.id = l.target_id
             WHERE i.id IS NULL AND l.link_type IN ('Artist', 'AlbumArtist')",
        )
        .fetch_all(&mut *tx)
        .await?;
        let ts = now();
        for (old, name, _) in dangling {
            let new = folders
                .get(&name.trim().to_lowercase())
                .copied()
                .unwrap_or_else(|| by_name(&name));
            sqlx::query(
                "INSERT OR IGNORE INTO items (id, kind, name, sort_name, is_folder, created_at, updated_at)
                 VALUES (?, 'MusicArtist', ?, ?, 0, ?, ?)",
            )
            .bind(new.to_n())
            .bind(&name)
            .bind(sort_name(&name))
            .bind(&ts)
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
            let r =
                sqlx::query("UPDATE item_links SET target_id = ? WHERE target_id = ? AND name = ?")
                    .bind(new.to_n())
                    .bind(&old)
                    .bind(&name)
                    .execute(&mut *tx)
                    .await?;
            moved += r.rows_affected();
        }
        tx.commit().await?;
        Ok(moved)
    }

    /// Delete by-name artists and genres nothing links to any more, as
    /// upstream's artist and genre validators do. Watch history and
    /// favourites stay (they are keyed by id) and come back with the item.
    pub async fn remove_unlinked_names(&self) -> Result<u64> {
        let r = sqlx::query(
            "DELETE FROM items
             WHERE kind IN ('MusicArtist', 'MusicGenre') AND library_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM item_links l WHERE l.target_id = items.id)",
        )
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    /// Every track of a library with its last-known lyrics file.
    pub async fn lyric_rows(&self, library_id: JfId) -> Result<Vec<LyricRow>> {
        Ok(sqlx::query_as(
            "SELECT id, path, lyric_path FROM items
             WHERE library_id = ? AND kind = 'Audio' AND path IS NOT NULL
             ORDER BY path",
        )
        .bind(library_id.to_n())
        .fetch_all(&self.pool)
        .await?)
    }

    /// Record lyrics files found (or gone).
    pub async fn set_lyric_paths(&self, changes: &[(JfId, Option<String>)]) -> Result<()> {
        let mut tx = self.write_tx().await?;
        for (id, path) in changes {
            sqlx::query("UPDATE items SET lyric_path = ? WHERE id = ?")
                .bind(path)
                .bind(id.to_n())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Albums with no cover art file next to them whose first track hasn't
    /// been checked for embedded art since it last changed.
    pub async fn embedded_art_targets(&self, library_id: JfId) -> Result<Vec<ArtTarget>> {
        let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT a.id, t.path, t.id || ':' || COALESCE(t.file_modified_at, '') AS stamp,
                    a.embedded_art_from
             FROM items a
             JOIN items t ON t.id = (
                 SELECT x.id FROM items x WHERE x.album_id = a.id AND x.kind = 'Audio'
                 ORDER BY x.parent_index_number IS NULL, x.parent_index_number,
                          x.index_number IS NULL, x.index_number, x.path
                 LIMIT 1)
             WHERE a.library_id = ? AND a.kind = 'MusicAlbum'
               AND NOT EXISTS (SELECT 1 FROM item_images i WHERE i.item_id = a.id
                               AND i.image_type = 'Primary' AND i.source = 'local')",
        )
        .bind(library_id.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter(|(_, _, stamp, done)| done.as_deref() != Some(stamp.as_str()))
            .filter_map(|(id, path, stamp, _)| {
                Some(ArtTarget {
                    album_id: id.parse().ok()?,
                    track_path: path,
                    stamp,
                })
            })
            .collect())
    }

    /// Albums that have both cover art next to them and art taken from a
    /// track: the embedded copy is no longer needed.
    pub async fn superseded_embedded_art(&self, library_id: JfId) -> Result<Vec<(JfId, String)>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT e.item_id, e.path FROM item_images e JOIN items a ON a.id = e.item_id
             WHERE a.library_id = ? AND e.source = 'embedded' AND e.image_type = 'Primary'
               AND EXISTS (SELECT 1 FROM item_images l WHERE l.item_id = e.item_id
                           AND l.image_type = 'Primary' AND l.source = 'local')",
        )
        .bind(library_id.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, p)| Some((id.parse().ok()?, p)))
            .collect())
    }

    /// Every album's art taken from a track, with its file.
    pub async fn embedded_art(&self, library_id: JfId) -> Result<Vec<(JfId, String)>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT e.item_id, e.path FROM item_images e JOIN items a ON a.id = e.item_id
             WHERE a.library_id = ? AND e.source = 'embedded'",
        )
        .bind(library_id.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, p)| Some((id.parse().ok()?, p)))
            .collect())
    }

    /// Note that an album's embedded art was looked for in this track.
    pub async fn set_embedded_art_from(&self, album_id: JfId, stamp: &str) -> Result<()> {
        sqlx::query("UPDATE items SET embedded_art_from = ? WHERE id = ?")
            .bind(stamp)
            .bind(album_id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Links of many items at once, in tag order.
    pub async fn links_for(&self, ids: &[JfId]) -> Result<HashMap<JfId, Vec<Link>>> {
        let mut out: HashMap<JfId, Vec<Link>> = HashMap::new();
        for chunk in ids.chunks(500) {
            let mut q = sqlx::QueryBuilder::new(
                "SELECT item_id, link_type, name, target_id FROM item_links WHERE item_id IN (",
            );
            let mut sep = q.separated(", ");
            for id in chunk {
                sep.push_bind(id.to_n());
            }
            q.push(") ORDER BY item_id, link_type, position");
            let rows: Vec<(String, String, String, String)> =
                q.build_query_as().fetch_all(&self.pool).await?;
            for (item, lt, name, target) in rows {
                let link_type = match lt.as_str() {
                    "Artist" => LinkType::Artist,
                    "AlbumArtist" => LinkType::AlbumArtist,
                    "Genre" => LinkType::Genre,
                    _ => continue,
                };
                let (Ok(item), Ok(target_id)) = (item.parse(), target.parse()) else {
                    continue;
                };
                out.entry(item).or_default().push(Link {
                    link_type,
                    name,
                    target_id,
                });
            }
        }
        Ok(out)
    }
}
