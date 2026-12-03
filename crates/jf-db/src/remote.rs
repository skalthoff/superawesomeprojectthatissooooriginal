//! Internet metadata bookkeeping: which items still need a lookup, and
//! writing what the lookup found without overwriting what matters more.
//!
//! Precedence, highest first: fields the user locked, NFO files, metadata
//! imported from Jellyfin, then internet metadata. An automatic lookup
//! only fills fields that are empty; an explicit "replace all" refresh
//! overwrites everything that isn't locked.

use std::collections::{BTreeMap, HashMap};

use jf_core::id::JfId;
use jf_core::item::{ItemKind, sort_name};
use sqlx::FromRow;

use crate::{Db, MetadataUpdate, Result, now};

/// Outcome of a lookup, stored per item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteStatus {
    /// Metadata was fetched.
    Ok,
    /// The service has no match; try again later (the item may be new
    /// there, or renamed here).
    NotFound,
    /// The service failed; try again soon.
    Error,
    /// Metadata came from Jellyfin; never fetch automatically.
    Imported,
}

impl RemoteStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NotFound => "not_found",
            Self::Error => "error",
            Self::Imported => "imported",
        }
    }
}

/// Whether a lookup may overwrite fields that already have a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteMode {
    /// Only fill empty fields (automatic lookups).
    FillMissing,
    /// Overwrite every unlocked field (an explicit "replace all" refresh).
    ReplaceAll,
}

/// An item to look up.
#[derive(Debug, Clone)]
pub struct RemoteTarget {
    pub id: JfId,
    pub kind: ItemKind,
    pub name: String,
    pub production_year: Option<i32>,
    pub index_number: Option<i32>,
    pub parent_index_number: Option<i32>,
    pub series_id: Option<JfId>,
    pub season_id: Option<JfId>,
    pub parent_id: Option<JfId>,
    /// Provider name (`Tmdb`, `Imdb`, `MusicBrainzAlbum`, ...) to id.
    pub provider_ids: BTreeMap<String, String>,
    /// Image types the item already has from a source other than a
    /// download (local files, embedded art, Jellyfin's).
    pub own_image_types: Vec<String>,
    /// The item's metadata JSON (`AlbumArtists`, `Genres`, ...).
    pub metadata: serde_json::Value,
}

#[derive(FromRow)]
struct TargetRow {
    id: String,
    kind: String,
    name: String,
    production_year: Option<i64>,
    index_number: Option<i64>,
    parent_index_number: Option<i64>,
    series_id: Option<String>,
    season_id: Option<String>,
    parent_id: Option<String>,
    metadata: Option<String>,
}

const TARGET_COLUMNS: &str = "i.id, i.kind, i.name, i.production_year, i.index_number,
    i.parent_index_number, i.series_id, i.season_id, i.parent_id, i.metadata";

/// Locked with `["All"]` (NFO `<lockdata>` or Jellyfin's LockData).
const NOT_LOCKED: &str = "(i.locked_fields IS NULL OR NOT EXISTS (SELECT 1 FROM json_each(i.locked_fields) WHERE lower(value) = 'all'))";

fn to_i32(v: Option<i64>) -> Option<i32> {
    v.and_then(|n| i32::try_from(n).ok())
}

impl Db {
    /// Items of `kinds` that are due for a lookup: never looked up, or
    /// whose last lookup failed and may be retried now. With `library_id`
    /// `None`, items outside any library (artists known only by name).
    /// Items locked as a whole and items imported from Jellyfin are left
    /// out.
    pub async fn remote_targets(
        &self,
        library_id: Option<JfId>,
        kinds: &[ItemKind],
    ) -> Result<Vec<RemoteTarget>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let mut q = sqlx::QueryBuilder::new(format!(
            "SELECT {TARGET_COLUMNS} FROM items i
             LEFT JOIN item_remote_state r ON r.item_id = i.id
             WHERE {NOT_LOCKED} AND "
        ));
        match library_id {
            Some(l) => {
                q.push("i.library_id = ").push_bind(l.to_n());
            }
            None => {
                q.push("i.library_id IS NULL");
            }
        }
        q.push(
            " AND (r.item_id IS NULL OR (r.status IN ('not_found', 'error') AND r.retry_after <= ",
        )
        .push_bind(now())
        .push(")) AND i.kind IN (");
        let mut sep = q.separated(", ");
        for k in kinds {
            sep.push_bind(k.as_str());
        }
        q.push(") ORDER BY i.sort_name");
        let rows: Vec<TargetRow> = q.build_query_as().fetch_all(&self.pool).await?;
        self.complete_targets(rows).await
    }

    /// One item as a lookup target, whatever its lookup state. For explicit
    /// refreshes.
    pub async fn remote_target(&self, id: JfId) -> Result<Option<RemoteTarget>> {
        let rows: Vec<TargetRow> = sqlx::query_as(&format!(
            "SELECT {TARGET_COLUMNS} FROM items i WHERE i.id = ?"
        ))
        .bind(id.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(self.complete_targets(rows).await?.into_iter().next())
    }

    async fn complete_targets(&self, rows: Vec<TargetRow>) -> Result<Vec<RemoteTarget>> {
        let mut out: Vec<RemoteTarget> = rows
            .into_iter()
            .filter_map(|r| {
                Some(RemoteTarget {
                    id: r.id.parse().ok()?,
                    kind: r.kind.parse().ok()?,
                    name: r.name,
                    production_year: to_i32(r.production_year),
                    index_number: to_i32(r.index_number),
                    parent_index_number: to_i32(r.parent_index_number),
                    series_id: r.series_id.and_then(|s| s.parse().ok()),
                    season_id: r.season_id.and_then(|s| s.parse().ok()),
                    parent_id: r.parent_id.and_then(|s| s.parse().ok()),
                    provider_ids: BTreeMap::new(),
                    own_image_types: Vec::new(),
                    metadata: r
                        .metadata
                        .and_then(|m| serde_json::from_str(&m).ok())
                        .unwrap_or_else(|| serde_json::json!({})),
                })
            })
            .collect();
        let ids: Vec<JfId> = out.iter().map(|t| t.id).collect();
        let mut provider_ids = self.external_ids_for(&ids).await?;
        let mut images: HashMap<JfId, Vec<String>> = HashMap::new();
        for chunk in ids.chunks(500) {
            let mut q = sqlx::QueryBuilder::new(
                "SELECT DISTINCT item_id, image_type FROM item_images
                 WHERE source != 'remote' AND item_id IN (",
            );
            let mut sep = q.separated(", ");
            for id in chunk {
                sep.push_bind(id.to_n());
            }
            q.push(")");
            let rows: Vec<(String, String)> = q.build_query_as().fetch_all(&self.pool).await?;
            for (item, kind) in rows {
                if let Ok(id) = item.parse() {
                    images.entry(id).or_default().push(kind);
                }
            }
        }
        for t in &mut out {
            t.provider_ids = provider_ids.remove(&t.id).unwrap_or_default();
            t.own_image_types = images.remove(&t.id).unwrap_or_default();
        }
        Ok(out)
    }

    /// Provider ids of many items.
    pub async fn external_ids_for(
        &self,
        ids: &[JfId],
    ) -> Result<HashMap<JfId, BTreeMap<String, String>>> {
        let mut out: HashMap<JfId, BTreeMap<String, String>> = HashMap::new();
        for chunk in ids.chunks(500) {
            let mut q = sqlx::QueryBuilder::new(
                "SELECT item_id, provider, value FROM item_external_ids WHERE item_id IN (",
            );
            let mut sep = q.separated(", ");
            for id in chunk {
                sep.push_bind(id.to_n());
            }
            q.push(")");
            let rows: Vec<(String, String, String)> =
                q.build_query_as().fetch_all(&self.pool).await?;
            for (item, provider, value) in rows {
                if let Ok(id) = item.parse() {
                    out.entry(id).or_default().insert(provider, value);
                }
            }
        }
        Ok(out)
    }

    /// Record a lookup's outcome. `retry_after` matters for `NotFound` and
    /// `Error`.
    pub async fn set_remote_state(
        &self,
        id: JfId,
        status: RemoteStatus,
        retry_after: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO item_remote_state (item_id, status, fetched_at, retry_after)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(item_id) DO UPDATE SET status = excluded.status,
                fetched_at = excluded.fetched_at, retry_after = excluded.retry_after",
        )
        .bind(id.to_n())
        .bind(status.as_str())
        .bind(now())
        .bind(retry_after.map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Mark items whose metadata came from Jellyfin, so automatic lookups
    /// leave them alone. Items already looked up keep their state.
    pub async fn mark_remote_imported(&self, ids: &[JfId]) -> Result<()> {
        let at = now();
        let mut tx = self.pool.begin().await?;
        for id in ids {
            sqlx::query(
                "INSERT INTO item_remote_state (item_id, status, fetched_at)
                 VALUES (?, 'imported', ?) ON CONFLICT(item_id) DO NOTHING",
            )
            .bind(id.to_n())
            .bind(&at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The lookup status of an item, if it has one.
    pub async fn remote_status(&self, id: JfId) -> Result<Option<String>> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT status FROM item_remote_state WHERE item_id = ?")
                .bind(id.to_n())
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|(s,)| s))
    }

    /// Write internet metadata. Locked fields are never touched. With
    /// [`RemoteMode::FillMissing`] only empty fields are filled, and the
    /// name only replaces one taken from the file name (no NFO title).
    pub async fn apply_remote_metadata(
        &self,
        id: JfId,
        u: &MetadataUpdate,
        mode: RemoteMode,
    ) -> Result<()> {
        let replace = mode == RemoteMode::ReplaceAll;
        let mut tx = self.pool.begin().await?;
        let row: Option<(Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT metadata, locked_fields, metadata_refreshed_at FROM items WHERE id = ?",
        )
        .bind(id.to_n())
        .fetch_optional(&mut *tx)
        .await?;
        let Some((metadata, locked, refreshed_at)) = row else {
            return Ok(());
        };
        let locked: Vec<String> = locked
            .and_then(|l| serde_json::from_str(&l).ok())
            .unwrap_or_default();
        let is_locked = |f: &str| {
            locked
                .iter()
                .any(|l| l.eq_ignore_ascii_case(f) || l.eq_ignore_ascii_case("All"))
        };
        if is_locked("All") {
            return Ok(());
        }
        let mut meta: serde_json::Map<String, serde_json::Value> = metadata
            .and_then(|m| serde_json::from_str(&m).ok())
            .unwrap_or_default();
        for (k, v) in &u.metadata {
            if is_locked(k) {
                continue;
            }
            let empty = match meta.get(k) {
                None | Some(serde_json::Value::Null) => true,
                Some(serde_json::Value::Array(a)) => a.is_empty(),
                Some(serde_json::Value::String(s)) => s.is_empty(),
                _ => false,
            };
            if replace || empty {
                meta.insert(k.clone(), v.clone());
            }
        }
        if !u.provider_ids.is_empty() {
            let ids = meta
                .entry("ProviderIds")
                .or_insert_with(|| serde_json::json!({}));
            if let Some(obj) = ids.as_object_mut() {
                for (k, v) in &u.provider_ids {
                    if replace || !obj.contains_key(k) {
                        obj.insert(k.clone(), serde_json::Value::String(v.clone()));
                    }
                }
            }
        }
        // The scanner names items after their files; a looked-up name is
        // better, unless an NFO file already gave one.
        let name = u
            .name
            .as_ref()
            .filter(|_| !is_locked("Name") && (replace || refreshed_at.is_none()));
        let set = |col: &str| {
            if replace {
                format!("{col} = COALESCE(?, {col})")
            } else {
                format!("{col} = COALESCE({col}, ?)")
            }
        };
        let sql = format!(
            "UPDATE items SET
                name = COALESCE(?, name),
                sort_name = COALESCE(?, sort_name),
                {}, {}, {}, {}, {}, {}, {}, {}, {},
                run_time_ticks = COALESCE(run_time_ticks, ?),
                metadata = ?,
                metadata_refreshed_at = ?,
                updated_at = ?
             WHERE id = ?",
            set("original_title"),
            set("overview"),
            set("tagline"),
            set("official_rating"),
            set("community_rating"),
            set("critic_rating"),
            set("production_year"),
            set("premiere_date"),
            set("end_date"),
        );
        let keep = |field: &str| !is_locked(field);
        sqlx::query(&sql)
            .bind(name)
            .bind(name.map(|n| sort_name(n)))
            .bind(u.original_title.as_ref().filter(|_| keep("OriginalTitle")))
            .bind(u.overview.as_ref().filter(|_| keep("Overview")))
            .bind(u.tagline.as_ref().filter(|_| keep("Tagline")))
            .bind(
                u.official_rating
                    .as_ref()
                    .filter(|_| keep("OfficialRating")),
            )
            .bind(u.community_rating.filter(|_| keep("CommunityRating")))
            .bind(u.critic_rating.filter(|_| keep("CriticRating")))
            .bind(u.production_year.filter(|_| keep("ProductionYear")))
            .bind(
                u.premiere_date
                    .filter(|_| keep("PremiereDate"))
                    .map(|d| d.to_string()),
            )
            .bind(
                u.end_date
                    .filter(|_| keep("EndDate"))
                    .map(|d| d.to_string()),
            )
            .bind(u.run_time_ticks)
            .bind(serde_json::Value::Object(meta).to_string())
            .bind(now())
            .bind(now())
            .bind(id.to_n())
            .execute(&mut *tx)
            .await?;
        let conflict = if replace {
            "DO UPDATE SET value = excluded.value"
        } else {
            "DO NOTHING"
        };
        for (provider, value) in &u.provider_ids {
            sqlx::query(&format!(
                "INSERT INTO item_external_ids (item_id, provider, value) VALUES (?, ?, ?)
                 ON CONFLICT(item_id, provider) {conflict}"
            ))
            .bind(id.to_n())
            .bind(provider)
            .bind(value)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
