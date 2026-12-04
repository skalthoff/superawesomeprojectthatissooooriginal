//! Libraries ("virtual folders" in Jellyfin's API) and applying scan
//! results to the item tree.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use jf_core::item::{ItemKind, ScannedItem, sort_name};
use sqlx::FromRow;

use crate::{Db, DbError, Result, now, parse_time};

/// A library.
#[derive(Debug, Clone)]
pub struct LibraryRecord {
    pub id: JfId,
    pub name: String,
    pub collection_type: Option<String>,
    pub paths: Vec<String>,
    /// Jellyfin `LibraryOptions` JSON.
    pub options: serde_json::Value,
    pub last_scan_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct LibraryRow {
    id: String,
    name: String,
    collection_type: Option<String>,
    paths: String,
    options: String,
    last_scan_at: Option<String>,
}

impl TryFrom<LibraryRow> for LibraryRecord {
    type Error = DbError;

    fn try_from(r: LibraryRow) -> Result<Self> {
        Ok(Self {
            id: r.id.parse().unwrap_or_default(),
            name: r.name,
            collection_type: r.collection_type,
            paths: serde_json::from_str(&r.paths)?,
            options: serde_json::from_str(&r.options)?,
            last_scan_at: r.last_scan_at.as_deref().map(parse_time),
        })
    }
}

/// What applying a scan changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanStats {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    /// The items the scan added.
    pub added_ids: Vec<JfId>,
    /// The items the scan removed.
    pub removed_ids: Vec<JfId>,
}

/// The id Jellyfin gives a library's CollectionFolder. Its folder lives at
/// `<config>/root/default/<name>`, which upstream shortens to a path
/// relative to its data folder before hashing.
#[must_use]
pub fn library_id_for_name(name: &str) -> JfId {
    JfId::for_item(
        ItemKind::CollectionFolder.type_full_name(),
        &format!("root\\default\\{name}"),
        false,
    )
}

/// A hash of everything the scanner found out about an item.
/// Each stored item of a library: id to (path, scan fingerprint).
async fn stored_fingerprints(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    library_id: JfId,
) -> Result<HashMap<String, (Option<String>, Option<String>)>> {
    let rows: Vec<(String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT id, path, scan_fingerprint FROM items WHERE library_id = ?")
            .bind(library_id.to_n())
            .fetch_all(&mut **tx)
            .await?;
    Ok(rows.into_iter().map(|(id, p, f)| (id, (p, f))).collect())
}

impl Db {
    /// Each stored item of a library: id to (path, scan fingerprint), read
    /// as one JSON row.
    pub(crate) async fn stored_fingerprints(
        &self,
        library_id: JfId,
    ) -> Result<HashMap<String, (Option<String>, Option<String>)>> {
        let rows: Vec<(String, Option<String>, Option<String>)> = self
            .json_rows_bound(
                "SELECT json_group_array(json_array(id, path, scan_fingerprint))
                 FROM items WHERE library_id = ?",
                &library_id.to_n(),
            )
            .await?;
        Ok(rows.into_iter().map(|(id, p, f)| (id, (p, f))).collect())
    }
}

fn scan_fingerprint(item: &ScannedItem) -> String {
    use md5::{Digest, Md5};
    format!("{:x}", Md5::digest(format!("{item:?}").as_bytes()))
}

const LIBRARY_SELECT: &str =
    "SELECT l.id, i.name, l.collection_type, l.paths, l.options, l.last_scan_at
     FROM libraries l JOIN items i ON i.id = l.id";

impl Db {
    /// Create a library. Fails with [`DbError::DuplicateName`] if one with
    /// that name exists.
    pub async fn create_library(
        &self,
        name: &str,
        collection_type: Option<&str>,
        paths: &[String],
        options: &serde_json::Value,
    ) -> Result<LibraryRecord> {
        self.create_library_with_id(
            library_id_for_name(name),
            name,
            collection_type,
            paths,
            options,
        )
        .await
    }

    /// [`Db::create_library`] with a given id (used when importing).
    pub async fn create_library_with_id(
        &self,
        id: JfId,
        name: &str,
        collection_type: Option<&str>,
        paths: &[String],
        options: &serde_json::Value,
    ) -> Result<LibraryRecord> {
        if self
            .libraries()
            .await?
            .iter()
            .any(|l| l.name.eq_ignore_ascii_case(name) || l.id == id)
        {
            return Err(DbError::DuplicateName);
        }
        let mut tx = self.write_tx().await?;
        let ts = now();
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, is_folder, created_at, updated_at)
             VALUES (?, 'CollectionFolder', ?, ?, 1, ?, ?)",
        )
        .bind(id.to_n())
        .bind(name)
        .bind(sort_name(name))
        .bind(&ts)
        .bind(&ts)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO libraries (id, collection_type, paths, options) VALUES (?, ?, ?, ?)",
        )
        .bind(id.to_n())
        .bind(collection_type)
        .bind(serde_json::to_string(paths)?)
        .bind(options.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.library(id)
            .await?
            .ok_or(DbError::Sqlx(sqlx::Error::RowNotFound))
    }

    pub async fn libraries(&self) -> Result<Vec<LibraryRecord>> {
        let rows: Vec<LibraryRow> =
            sqlx::query_as(&format!("{LIBRARY_SELECT} ORDER BY i.sort_name"))
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter().map(LibraryRecord::try_from).collect()
    }

    pub async fn library(&self, id: JfId) -> Result<Option<LibraryRecord>> {
        let row: Option<LibraryRow> = sqlx::query_as(&format!("{LIBRARY_SELECT} WHERE l.id = ?"))
            .bind(id.to_n())
            .fetch_optional(&self.pool)
            .await?;
        row.map(LibraryRecord::try_from).transpose()
    }

    pub async fn update_library_paths(&self, id: JfId, paths: &[String]) -> Result<()> {
        sqlx::query("UPDATE libraries SET paths = ? WHERE id = ?")
            .bind(serde_json::to_string(paths)?)
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn update_library_options(
        &self,
        id: JfId,
        options: &serde_json::Value,
    ) -> Result<()> {
        sqlx::query("UPDATE libraries SET options = ? WHERE id = ?")
            .bind(options.to_string())
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn rename_library(&self, id: JfId, name: &str) -> Result<()> {
        sqlx::query("UPDATE items SET name = ?, sort_name = ?, updated_at = ? WHERE id = ?")
            .bind(name)
            .bind(sort_name(name))
            .bind(now())
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Delete a library and every item in it.
    pub async fn delete_library(&self, id: JfId) -> Result<()> {
        let mut tx = self.write_tx().await?;
        sqlx::query("DELETE FROM items WHERE library_id = ?")
            .bind(id.to_n())
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM items WHERE id = ?")
            .bind(id.to_n())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Make the library's items match a scan: insert new items, update
    /// changed ones and remove items no longer on disk.
    ///
    /// Names and years that metadata has filled in are kept; the scan only
    /// sets them on items that have not had a metadata refresh.
    pub async fn apply_scan(&self, library_id: JfId, items: &[ScannedItem]) -> Result<ScanStats> {
        // Read what's stored before taking the write lock: on a 180k-item
        // library this read takes seconds through row-at-a-time fetching,
        // and every other write (playback state, favourites) would wait
        // behind it. Only the scanner writes paths and fingerprints.
        let mut existing = self.stored_fingerprints(library_id).await?;
        let mut tx = self.write_tx().await?;
        // Parents may come after children in scan order; check foreign keys
        // at commit.
        sqlx::query("PRAGMA defer_foreign_keys = ON")
            .execute(&mut *tx)
            .await?;

        // Items that changed kind (or id) at the same path go first, before
        // any stored fingerprint is trusted: deleting a folder takes its
        // children with it, and those must then be written again.
        let mut replaced = Vec::new();
        {
            let by_path: HashMap<&str, &str> = existing
                .iter()
                .filter_map(|(id, (path, _))| Some((path.as_deref()?, id.as_str())))
                .collect();
            for item in items {
                if let Some(path) = &item.path
                    && let Some(old) = by_path.get(path.as_str())
                    && *old != item.id.to_n()
                {
                    replaced.push((*old).to_owned());
                }
            }
        }
        if !replaced.is_empty() {
            for id in &replaced {
                sqlx::query("DELETE FROM items WHERE id = ?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            existing = stored_fingerprints(&mut tx, library_id).await?;
        }
        let mut stats = ScanStats::default();
        let ts = now();

        for item in items {
            let id = item.id.to_n();
            let fingerprint = scan_fingerprint(item);
            if existing
                .get(&id)
                .is_some_and(|(_, f)| f.as_deref() == Some(fingerprint.as_str()))
            {
                // Exactly what the last scan stored.
                stats.updated += 1;
                continue;
            }
            if let Some(path) = &item.path {
                // An item that changed kind (or id) at the same path.
                sqlx::query("DELETE FROM items WHERE path = ? AND id != ?")
                    .bind(path)
                    .bind(&id)
                    .execute(&mut *tx)
                    .await?;
            }
            let is_new = !existing.contains_key(&id);
            sqlx::query(
                "INSERT INTO items (
                    id, kind, parent_id, library_id, series_id, season_id, owner_id,
                    primary_version_id, extra_type, name, sort_name, path, is_folder,
                    is_virtual, video_type, additional_parts, production_year,
                    premiere_date, index_number, index_number_end, parent_index_number,
                    container, size, file_modified_at, in_mixed_folder, album_id,
                    scan_fingerprint, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(id) DO UPDATE SET
                    kind = excluded.kind,
                    parent_id = excluded.parent_id,
                    library_id = excluded.library_id,
                    series_id = excluded.series_id,
                    season_id = excluded.season_id,
                    owner_id = excluded.owner_id,
                    primary_version_id = COALESCE(
                        (SELECT primary_id FROM version_links WHERE alt_id = excluded.id),
                        excluded.primary_version_id),
                    extra_type = excluded.extra_type,
                    name = CASE WHEN items.metadata_refreshed_at IS NULL
                                THEN excluded.name ELSE items.name END,
                    sort_name = CASE WHEN items.metadata_refreshed_at IS NULL
                                THEN excluded.sort_name ELSE items.sort_name END,
                    path = excluded.path,
                    is_folder = excluded.is_folder,
                    is_virtual = excluded.is_virtual,
                    video_type = excluded.video_type,
                    additional_parts = excluded.additional_parts,
                    production_year = COALESCE(items.production_year, excluded.production_year),
                    premiere_date = COALESCE(items.premiere_date, excluded.premiere_date),
                    index_number = CASE WHEN items.metadata_refreshed_at IS NULL
                                THEN COALESCE(excluded.index_number, items.index_number)
                                ELSE COALESCE(items.index_number, excluded.index_number) END,
                    index_number_end = CASE WHEN items.metadata_refreshed_at IS NULL
                                THEN COALESCE(excluded.index_number_end, items.index_number_end)
                                ELSE COALESCE(items.index_number_end, excluded.index_number_end) END,
                    parent_index_number = CASE WHEN items.metadata_refreshed_at IS NULL
                                THEN COALESCE(excluded.parent_index_number, items.parent_index_number)
                                ELSE COALESCE(items.parent_index_number, excluded.parent_index_number) END,
                    container = excluded.container,
                    size = excluded.size,
                    file_modified_at = excluded.file_modified_at,
                    in_mixed_folder = excluded.in_mixed_folder,
                    album_id = excluded.album_id,
                    scan_fingerprint = excluded.scan_fingerprint,
                    updated_at = CASE WHEN items.file_modified_at IS excluded.file_modified_at
                                      AND items.size IS excluded.size
                                      AND items.parent_id IS excluded.parent_id
                                 THEN items.updated_at ELSE excluded.updated_at END",
            )
            .bind(&id)
            .bind(item.kind.as_str())
            .bind(item.parent_id.map(|p| p.to_n()))
            .bind(library_id.to_n())
            .bind(item.series_id.map(|p| p.to_n()))
            .bind(item.season_id.map(|p| p.to_n()))
            .bind(item.owner_id.map(|p| p.to_n()))
            .bind(item.primary_version_id.map(|p| p.to_n()))
            .bind(item.extra_type)
            .bind(&item.name)
            .bind(sort_name(&item.name))
            .bind(&item.path)
            .bind(item.kind.is_folder())
            .bind(item.is_virtual)
            .bind(item.video_type.map(|v| v.as_str()))
            .bind(
                (!item.additional_parts.is_empty())
                    .then(|| serde_json::to_string(&item.additional_parts))
                    .transpose()?,
            )
            .bind(item.production_year)
            .bind(item.premiere_date.map(|d| d.to_string()))
            .bind(item.index_number)
            .bind(item.index_number_end)
            .bind(item.parent_index_number)
            .bind(&item.container)
            .bind(item.size.and_then(|s| i64::try_from(s).ok()))
            .bind(item.file_modified_at.map(|t| {
                t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
            }))
            .bind(item.in_mixed_folder)
            .bind(item.album_id.map(|a| a.to_n()))
            .bind(&fingerprint)
            .bind(&ts)
            .bind(&ts)
            .execute(&mut *tx)
            .await?;
            if is_new {
                stats.added += 1;
                stats.added_ids.push(item.id);
            } else {
                stats.updated += 1;
            }
        }

        let seen: HashSet<String> = items.iter().map(|i| i.id.to_n()).collect();
        for id in existing.keys().filter(|id| !seen.contains(*id)) {
            // Deleting a season also removes its episodes, so count what
            // the scan no longer has rather than rows affected.
            sqlx::query("DELETE FROM items WHERE id = ?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            stats.removed += 1;
            if let Ok(id) = id.parse() {
                stats.removed_ids.push(id);
            }
        }
        sqlx::query("UPDATE libraries SET last_scan_at = ? WHERE id = ?")
            .bind(&ts)
            .bind(library_id.to_n())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(stats)
    }
}
