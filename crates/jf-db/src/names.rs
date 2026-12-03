//! People, genres and studios: names stored in each item's metadata that
//! clients browse as if they were items of their own.
//!
//! Their ids are Jellyfin-style hashes of the kind and the lowercase name,
//! which can't be reversed, so [`Db::sync_names`] keeps a table of the
//! names in use for [`Db::name_by_id`].

use jf_core::id::JfId;
use jf_core::item::ItemKind;
use sqlx::QueryBuilder;

use crate::{Db, Result};

/// The metadata key that holds names of this kind, and whether entries
/// are objects with a `Name` (people) or plain strings.
fn source(kind: ItemKind) -> Option<(&'static str, bool)> {
    match kind {
        ItemKind::Person => Some(("$.People", true)),
        ItemKind::Genre => Some(("$.Genres", false)),
        ItemKind::Studio => Some(("$.Studios", false)),
        _ => None,
    }
}

/// The id clients see for a name of this kind.
#[must_use]
pub fn name_id(kind: ItemKind, name: &str) -> JfId {
    JfId::for_item(kind.type_full_name(), &name.to_lowercase(), false)
}

/// Which names to list.
#[derive(Debug, Clone, Default)]
pub struct NameQuery {
    /// Case-insensitive substring of the name.
    pub search: Option<String>,
    /// Only names on items in these libraries; `None` for all.
    pub library_ids: Option<Vec<JfId>>,
    /// Only names on items of these kinds.
    pub item_kinds: Vec<ItemKind>,
    /// Only people of these types (Actor, Director, ...).
    pub person_types: Vec<String>,
    pub start_index: u32,
    pub limit: Option<u32>,
}

impl Db {
    /// Names of one kind on visible items, sorted, with the total count.
    pub async fn names(&self, kind: ItemKind, nq: &NameQuery) -> Result<(Vec<String>, u64)> {
        let Some((path, objects)) = source(kind) else {
            return Ok((Vec::new(), 0));
        };
        let value = if objects {
            "json_extract(n.value, '$.Name')"
        } else {
            "n.value"
        };
        let mut q = QueryBuilder::new("WITH found AS (SELECT ");
        q.push(value).push(" AS name, min(lower(").push(value);
        q.push(")) AS k FROM items i, json_each(i.metadata, ")
            .push_bind(path)
            .push(") n WHERE i.owner_id IS NULL AND ")
            .push(value)
            .push(" IS NOT NULL");
        if let Some(libs) = &nq.library_ids {
            q.push(" AND i.library_id IN (");
            let mut sep = q.separated(", ");
            sep.push("NULL");
            for l in libs {
                sep.push_bind(l.to_n());
            }
            q.push(")");
        }
        if !nq.item_kinds.is_empty() {
            q.push(" AND i.kind IN (");
            let mut sep = q.separated(", ");
            for k in &nq.item_kinds {
                sep.push_bind(k.as_str());
            }
            q.push(")");
        }
        if objects && !nq.person_types.is_empty() {
            q.push(" AND json_extract(n.value, '$.Type') IN (");
            let mut sep = q.separated(", ");
            for t in &nq.person_types {
                sep.push_bind(t.as_str());
            }
            q.push(")");
        }
        if let Some(s) = &nq.search {
            q.push(" AND instr(lower(")
                .push(value)
                .push("), ")
                .push_bind(s.to_lowercase())
                .push(") > 0");
        }
        q.push(" GROUP BY lower(").push(value).push("))");
        q.push(" SELECT name, (SELECT COUNT(*) FROM found) FROM found ORDER BY k LIMIT ");
        q.push_bind(nq.limit.map_or(-1, i64::from));
        q.push(" OFFSET ").push_bind(i64::from(nq.start_index));
        let rows: Vec<(String, i64)> = q.build_query_as().fetch_all(&self.pool).await?;
        let total = rows.first().map_or(0, |r| u64::try_from(r.1).unwrap_or(0));
        Ok((rows.into_iter().map(|r| r.0).collect(), total))
    }

    /// Record every person, genre and studio name in use so their ids can
    /// be looked up. Cheap to repeat: existing names are left alone.
    pub async fn sync_names(&self) -> Result<()> {
        for kind in [ItemKind::Person, ItemKind::Genre, ItemKind::Studio] {
            let (all, _) = self.names(kind, &NameQuery::default()).await?;
            let mut tx = self.pool.begin().await?;
            for name in all {
                sqlx::query(
                    "INSERT INTO names (id, kind, name) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
                )
                .bind(name_id(kind, &name).to_n())
                .bind(kind.as_str())
                .bind(&name)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
        }
        Ok(())
    }

    /// The person, genre or studio behind an id, if it has been recorded.
    pub async fn name_by_id(&self, id: JfId) -> Result<Option<(ItemKind, String)>> {
        let row: Option<(String, String)> =
            sqlx::query_as("SELECT kind, name FROM names WHERE id = ?")
                .bind(id.to_n())
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.and_then(|(k, n)| Some((k.parse::<ItemKind>().ok()?, n))))
    }
}
