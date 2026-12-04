//! Writing what metadata refreshes find: media facts, local metadata and
//! images.

use jf_core::id::JfId;
use jf_core::item::{ItemKind, sort_name};
use jf_core::media::MediaInfo;
use sqlx::FromRow;

use crate::{Db, Result, now};

/// An item whose file needs probing.
#[derive(Debug, Clone, FromRow)]
pub struct ProbeTarget {
    pub id: String,
    pub path: String,
    pub file_modified_at: Option<String>,
}

/// Fields read from local metadata (an NFO file). `None` leaves a field
/// as it is.
#[derive(Debug, Clone, Default)]
pub struct MetadataUpdate {
    pub name: Option<String>,
    pub original_title: Option<String>,
    pub forced_sort_name: Option<String>,
    pub overview: Option<String>,
    pub tagline: Option<String>,
    pub official_rating: Option<String>,
    pub community_rating: Option<f64>,
    pub critic_rating: Option<f64>,
    pub production_year: Option<i32>,
    pub premiere_date: Option<chrono::NaiveDate>,
    pub end_date: Option<chrono::NaiveDate>,
    pub index_number: Option<i32>,
    pub parent_index_number: Option<i32>,
    pub index_number_end: Option<i32>,
    pub run_time_ticks: Option<i64>,
    /// Merged into the item's metadata JSON, key by key.
    pub metadata: serde_json::Map<String, serde_json::Value>,
    /// Provider name to id, e.g. `Tmdb` to `348`.
    pub provider_ids: Vec<(String, String)>,
    /// Lock all fields against internet metadata.
    pub lock: bool,
}

/// An image to record for an item.
#[derive(Debug, Clone)]
pub struct ImageRecord {
    pub image_type: String,
    pub path: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub blurhash: Option<String>,
    pub modified_at: String,
}

impl Db {
    /// Video items in a library that were never probed, or whose file
    /// changed since.
    pub async fn items_needing_probe(&self, library_id: JfId) -> Result<Vec<ProbeTarget>> {
        let rows = sqlx::query_as(
            "SELECT id, path, file_modified_at FROM items
             WHERE library_id = ? AND path IS NOT NULL
               AND kind IN ('Movie', 'Episode', 'Video', 'Trailer', 'Audio')
               AND (media_probed_at IS NULL OR media_probed_at IS NOT file_modified_at)",
        )
        .bind(library_id.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// One item as a probe target, if it is a media file that wasn't
    /// probed (or tried) since it last changed.
    pub async fn probe_target(&self, id: JfId) -> Result<Option<ProbeTarget>> {
        let row = sqlx::query_as(
            "SELECT id, path, file_modified_at FROM items
             WHERE id = ? AND path IS NOT NULL
               AND kind IN ('Movie', 'Episode', 'Video', 'Trailer', 'Audio')
               AND (media_probed_at IS NULL OR media_probed_at IS NOT file_modified_at)",
        )
        .bind(id.to_n())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Store a probe result. `probed_at` is the file modification time it
    /// was taken at.
    pub async fn set_media_info(
        &self,
        id: JfId,
        info: &MediaInfo,
        probed_at: Option<&str>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE items SET media_info = ?, media_probed_at = ?,
                run_time_ticks = COALESCE(?, run_time_ticks),
                container = COALESCE(?, container)
             WHERE id = ?",
        )
        .bind(serde_json::to_string(info)?)
        .bind(probed_at.unwrap_or("probed"))
        .bind(info.run_time_ticks)
        .bind(&info.container)
        .bind(id.to_n())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Store media facts carried over from another server, many at once.
    /// Each entry's `probed_at` is the file modification time the facts
    /// belong to; an item stored with the time it has now isn't probed
    /// again until its file changes.
    pub async fn set_media_info_batch(
        &self,
        batch: &[(JfId, MediaInfo, Option<String>)],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        for (id, info, probed_at) in batch {
            sqlx::query(
                "UPDATE items SET media_info = ?, media_probed_at = ?,
                    run_time_ticks = COALESCE(?, run_time_ticks),
                    container = COALESCE(?, container)
                 WHERE id = ?",
            )
            .bind(serde_json::to_string(info)?)
            .bind(probed_at.as_deref().unwrap_or("imported"))
            .bind(info.run_time_ticks)
            .bind(&info.container)
            .bind(id.to_n())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Size and modification time of every media file item, as the last
    /// scan saw them.
    pub async fn media_file_facts(
        &self,
    ) -> Result<std::collections::HashMap<JfId, (Option<i64>, Option<String>)>> {
        let rows: Vec<(String, Option<i64>, Option<String>)> = sqlx::query_as(
            "SELECT id, size, file_modified_at FROM items
             WHERE path IS NOT NULL
               AND kind IN ('Movie', 'Episode', 'Video', 'Trailer', 'Audio')",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, size, m)| Some((id.parse().ok()?, (size, m))))
            .collect())
    }

    /// Mark a file as probed without a result (ffprobe failed), so it is
    /// retried only when the file changes.
    pub async fn mark_probe_failed(&self, id: JfId, probed_at: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE items SET media_probed_at = ? WHERE id = ?")
            .bind(probed_at.unwrap_or("failed"))
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The fingerprint local metadata was last read with.
    pub async fn local_fingerprint(&self, id: JfId) -> Result<Option<String>> {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT local_fingerprint FROM items WHERE id = ?")
                .bind(id.to_n())
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(f,)| f))
    }

    /// Apply local metadata, unless the user locked the item's fields.
    pub async fn apply_local_metadata(
        &self,
        id: JfId,
        u: &MetadataUpdate,
        fingerprint: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.write_tx().await?;
        let row: Option<(Option<String>, Option<String>)> =
            sqlx::query_as("SELECT metadata, locked_fields FROM items WHERE id = ?")
                .bind(id.to_n())
                .fetch_optional(&mut *tx)
                .await?;
        let Some((metadata, locked)) = row else {
            return Ok(());
        };
        let locked: Vec<String> = locked
            .and_then(|l| serde_json::from_str(&l).ok())
            .unwrap_or_default();
        // "All" (what `<lockdata>` writes) locks every field.
        let is_locked = |f: &str| {
            locked
                .iter()
                .any(|l| l.eq_ignore_ascii_case(f) || l.eq_ignore_ascii_case("All"))
        };
        let mut meta: serde_json::Map<String, serde_json::Value> = metadata
            .and_then(|m| serde_json::from_str(&m).ok())
            .unwrap_or_default();
        for (k, v) in &u.metadata {
            if !is_locked(k) {
                meta.insert(k.clone(), v.clone());
            }
        }
        if !u.provider_ids.is_empty() {
            let ids = meta
                .entry("ProviderIds")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(obj) = ids.as_object_mut() {
                for (k, v) in &u.provider_ids {
                    obj.insert(k.clone(), serde_json::Value::String(v.clone()));
                }
            }
        }
        let keep = |field: &str, v: bool| v && !is_locked(field);
        let name = u.name.as_ref().filter(|_| keep("Name", true));
        sqlx::query(
            "UPDATE items SET
                name = COALESCE(?, name),
                sort_name = COALESCE(?, sort_name),
                original_title = COALESCE(?, original_title),
                forced_sort_name = COALESCE(?, forced_sort_name),
                overview = COALESCE(?, overview),
                tagline = COALESCE(?, tagline),
                official_rating = COALESCE(?, official_rating),
                community_rating = COALESCE(?, community_rating),
                critic_rating = COALESCE(?, critic_rating),
                production_year = COALESCE(?, production_year),
                premiere_date = COALESCE(?, premiere_date),
                end_date = COALESCE(?, end_date),
                index_number = COALESCE(?, index_number),
                parent_index_number = COALESCE(?, parent_index_number),
                index_number_end = COALESCE(?, index_number_end),
                run_time_ticks = COALESCE(run_time_ticks, ?),
                metadata = ?,
                locked_fields = CASE WHEN ? THEN '[\"All\"]' ELSE locked_fields END,
                local_fingerprint = COALESCE(?, local_fingerprint),
                metadata_refreshed_at = ?,
                updated_at = ?
             WHERE id = ?",
        )
        .bind(name)
        .bind(name.map(|n| sort_name(n)))
        .bind(
            u.original_title
                .as_ref()
                .filter(|_| keep("OriginalTitle", true)),
        )
        .bind(
            u.forced_sort_name
                .as_ref()
                .filter(|_| keep("SortName", true)),
        )
        .bind(u.overview.as_ref().filter(|_| keep("Overview", true)))
        .bind(u.tagline.as_ref().filter(|_| keep("Tagline", true)))
        .bind(
            u.official_rating
                .as_ref()
                .filter(|_| keep("OfficialRating", true)),
        )
        .bind(u.community_rating.filter(|_| keep("CommunityRating", true)))
        .bind(u.critic_rating.filter(|_| keep("CriticRating", true)))
        .bind(u.production_year.filter(|_| keep("ProductionYear", true)))
        .bind(
            u.premiere_date
                .filter(|_| keep("PremiereDate", true))
                .map(|d| d.to_string()),
        )
        .bind(u.end_date.map(|d| d.to_string()))
        .bind(u.index_number)
        .bind(u.parent_index_number)
        .bind(u.index_number_end)
        .bind(u.run_time_ticks)
        .bind(serde_json::Value::Object(meta).to_string())
        .bind(u.lock)
        .bind(fingerprint)
        .bind(now())
        .bind(now())
        .bind(id.to_n())
        .execute(&mut *tx)
        .await?;
        for (provider, value) in &u.provider_ids {
            sqlx::query(
                "INSERT INTO item_external_ids (item_id, provider, value) VALUES (?, ?, ?)
                 ON CONFLICT(item_id, provider) DO UPDATE SET value = excluded.value",
            )
            .bind(id.to_n())
            .bind(provider)
            .bind(value)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Record the fingerprint without changing metadata (no NFO found).
    pub async fn set_local_fingerprint(&self, id: JfId, fingerprint: &str) -> Result<()> {
        sqlx::query("UPDATE items SET local_fingerprint = ? WHERE id = ?")
            .bind(fingerprint)
            .bind(id.to_n())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Replace an item's images from one source, leaving images from other
    /// sources alone. Each type is numbered from 0; local images come first
    /// so a poster next to the media wins over a downloaded one (and an
    /// uploaded one over both).
    pub async fn replace_images(
        &self,
        id: JfId,
        source: &str,
        images: &[ImageRecord],
    ) -> Result<()> {
        let mut tx = self.write_tx().await?;
        let others: Vec<StoredImage> = sqlx::query_as(
            "SELECT image_type, idx, path, width, height, blurhash, modified_at, source
             FROM item_images WHERE item_id = ? AND source != ? ORDER BY image_type, idx",
        )
        .bind(id.to_n())
        .bind(source)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM item_images WHERE item_id = ?")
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
        // Stable: within a source, keep the given order. Images a person
        // chose come first, then those next to the media.
        all.sort_by_key(|i| match i.source.as_str() {
            "user" => 0,
            "local" => 1,
            _ => 2,
        });
        let mut next: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
        for img in &all {
            let idx = next.entry(img.image_type.clone()).or_insert(0);
            sqlx::query(
                "INSERT INTO item_images
                   (item_id, image_type, idx, path, width, height, blurhash, modified_at, source)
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

    /// Items of a library with their kind, path and season facts, for a
    /// local metadata pass.
    pub async fn refresh_targets(&self, library_id: JfId) -> Result<Vec<RefreshTarget>> {
        // One JSON row: a whole library row by row costs seconds.
        let rows: Vec<RefreshTargetRow> = self
            .json_rows_bound(
                "SELECT json_group_array(json_object(
                    'id', i.id, 'kind', i.kind, 'path', i.path, 'video_type', i.video_type,
                    'index_number', i.index_number, 'name', i.name, 'series_path', s.path,
                    'local_fingerprint', i.local_fingerprint, 'parent_id', i.parent_id,
                    'in_mixed_folder', i.in_mixed_folder))
                 FROM items i LEFT JOIN items s ON s.id = i.series_id
                 WHERE i.library_id = ? AND i.kind != 'Folder'",
                &library_id.to_n(),
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some(RefreshTarget {
                    id: r.id.parse().ok()?,
                    kind: r.kind.parse().ok()?,
                    path: r.path,
                    is_disc: matches!(r.video_type.as_deref(), Some("Dvd" | "BluRay")),
                    index_number: r.index_number.and_then(|n| i32::try_from(n).ok()),
                    name: r.name,
                    series_path: r.series_path,
                    local_fingerprint: r.local_fingerprint,
                    parent_id: r.parent_id.and_then(|p| p.parse().ok()),
                    in_mixed_folder: r.in_mixed_folder,
                })
            })
            .collect())
    }

    /// Images of many items at once.
    pub async fn images_for(
        &self,
        ids: &[JfId],
    ) -> Result<std::collections::HashMap<JfId, Vec<StoredImage>>> {
        let mut out: std::collections::HashMap<JfId, Vec<StoredImage>> =
            std::collections::HashMap::new();
        for chunk in ids.chunks(500) {
            let mut q = sqlx::QueryBuilder::new(
                "SELECT item_id, image_type, idx, path, width, height, blurhash, modified_at, source
                 FROM item_images WHERE item_id IN (",
            );
            let mut sep = q.separated(", ");
            for id in chunk {
                sep.push_bind(id.to_n());
            }
            q.push(") ORDER BY item_id, image_type, idx");
            let rows: Vec<StoredImageWithItem> = q.build_query_as().fetch_all(&self.pool).await?;
            for r in rows {
                if let Ok(id) = r.item_id.parse() {
                    out.entry(id).or_default().push(r.image);
                }
            }
        }
        Ok(out)
    }

    /// Images of an item, by type and index.
    pub async fn item_images(&self, id: JfId) -> Result<Vec<StoredImage>> {
        let rows = sqlx::query_as(
            "SELECT image_type, idx, path, width, height, blurhash, modified_at, source
             FROM item_images WHERE item_id = ? ORDER BY image_type, idx",
        )
        .bind(id.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }
}

/// An item to refresh local metadata for.
#[derive(Debug, Clone)]
pub struct RefreshTarget {
    pub id: JfId,
    pub kind: ItemKind,
    pub path: Option<String>,
    pub is_disc: bool,
    pub index_number: Option<i32>,
    pub name: String,
    pub series_path: Option<String>,
    pub local_fingerprint: Option<String>,
    pub parent_id: Option<JfId>,
    pub in_mixed_folder: bool,
}

#[derive(Debug, serde::Deserialize)]
struct RefreshTargetRow {
    id: String,
    kind: String,
    path: Option<String>,
    video_type: Option<String>,
    index_number: Option<i64>,
    name: String,
    series_path: Option<String>,
    local_fingerprint: Option<String>,
    parent_id: Option<String>,
    #[serde(deserialize_with = "int_bool")]
    in_mixed_folder: bool,
}

/// SQLite's 0/1 as a bool.
fn int_bool<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    let n: i64 = serde::Deserialize::deserialize(d)?;
    Ok(n != 0)
}

/// A stored image.
#[derive(Debug, Clone, FromRow)]
pub struct StoredImage {
    pub image_type: String,
    pub idx: i64,
    pub path: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub blurhash: Option<String>,
    pub modified_at: String,
    pub source: String,
}

#[derive(FromRow)]
struct StoredImageWithItem {
    item_id: String,
    #[sqlx(flatten)]
    image: StoredImage,
}
