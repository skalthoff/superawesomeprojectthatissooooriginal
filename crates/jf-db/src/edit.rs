//! Saving the metadata editor: what the admin sends replaces what is
//! stored, including clearing a field, unlike a metadata refresh, which
//! only fills in what it finds.

use std::collections::BTreeMap;

use jf_core::id::JfId;
use jf_core::item::sort_name;
use serde_json::{Map, Value};
use sqlx::QueryBuilder;

use crate::{Db, Result, now};

/// A column the editor can set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditField {
    OriginalTitle,
    ForcedSortName,
    Overview,
    Tagline,
    OfficialRating,
    CommunityRating,
    CriticRating,
    ProductionYear,
    PremiereDate,
    EndDate,
    IndexNumber,
    ParentIndexNumber,
}

impl EditField {
    const fn column(self) -> &'static str {
        match self {
            Self::OriginalTitle => "original_title",
            Self::ForcedSortName => "forced_sort_name",
            Self::Overview => "overview",
            Self::Tagline => "tagline",
            Self::OfficialRating => "official_rating",
            Self::CommunityRating => "community_rating",
            Self::CriticRating => "critic_rating",
            Self::ProductionYear => "production_year",
            Self::PremiereDate => "premiere_date",
            Self::EndDate => "end_date",
            Self::IndexNumber => "index_number",
            Self::ParentIndexNumber => "parent_index_number",
        }
    }
}

/// A new value for an [`EditField`].
#[derive(Debug, Clone, PartialEq)]
pub enum EditValue {
    Text(String),
    Int(i64),
    Real(f64),
    /// Clear the field.
    Null,
}

/// What the editor sent. Fields it left out are not listed and stay as
/// they are.
#[derive(Debug, Clone, Default)]
pub struct ItemEdit {
    /// A new name; an empty name is ignored.
    pub name: Option<String>,
    pub fields: Vec<(EditField, EditValue)>,
    /// Metadata keys to replace; `Null` removes the key.
    pub metadata: Map<String, Value>,
    /// The complete set of provider ids, when sent.
    pub provider_ids: Option<BTreeMap<String, String>>,
    /// The item's locked fields afterwards.
    pub locked_fields: Vec<String>,
}

impl Db {
    /// Apply a metadata editor save.
    pub async fn edit_item(&self, id: JfId, e: &ItemEdit) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT metadata FROM items WHERE id = ?")
                .bind(id.to_n())
                .fetch_optional(&mut *tx)
                .await?;
        let Some((metadata,)) = row else {
            return Ok(());
        };
        let mut meta: Map<String, Value> = metadata
            .and_then(|m| serde_json::from_str(&m).ok())
            .unwrap_or_default();
        for (k, v) in &e.metadata {
            if v.is_null() {
                meta.remove(k);
            } else {
                meta.insert(k.clone(), v.clone());
            }
        }
        if let Some(ids) = &e.provider_ids {
            if ids.is_empty() {
                meta.remove("ProviderIds");
            } else {
                meta.insert(
                    "ProviderIds".into(),
                    Value::Object(
                        ids.iter()
                            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                            .collect(),
                    ),
                );
            }
        }

        let mut q = QueryBuilder::new("UPDATE items SET metadata = ");
        q.push_bind(Value::Object(meta).to_string());
        q.push(", locked_fields = ").push_bind(
            (!e.locked_fields.is_empty())
                .then(|| serde_json::to_string(&e.locked_fields))
                .transpose()?,
        );
        q.push(", updated_at = ").push_bind(now());
        if let Some(name) = e.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            q.push(", name = ").push_bind(name.to_owned());
            q.push(", sort_name = ").push_bind(sort_name(name));
        }
        for (field, value) in &e.fields {
            q.push(", ").push(field.column()).push(" = ");
            match value {
                EditValue::Text(t) => q.push_bind(t.clone()),
                EditValue::Int(i) => q.push_bind(*i),
                EditValue::Real(r) => q.push_bind(*r),
                EditValue::Null => q.push("NULL"),
            };
        }
        q.push(" WHERE id = ").push_bind(id.to_n());
        q.build().execute(&mut *tx).await?;

        if let Some(ids) = &e.provider_ids {
            sqlx::query("DELETE FROM item_external_ids WHERE item_id = ?")
                .bind(id.to_n())
                .execute(&mut *tx)
                .await?;
            for (provider, value) in ids {
                sqlx::query(
                    "INSERT INTO item_external_ids (item_id, provider, value) VALUES (?, ?, ?)",
                )
                .bind(id.to_n())
                .bind(provider)
                .bind(value)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
}
