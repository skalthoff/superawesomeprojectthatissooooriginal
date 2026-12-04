//! People, genres and studios: names stored in each item's metadata that
//! clients browse as if they were items of their own.
//!
//! Their ids are the ones Jellyfin gives them, so favourites and played
//! state imported from Jellyfin line up. Those are hashes, which can't be
//! reversed, so [`Db::sync_names`] keeps a table of the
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

/// The id clients see for a name of this kind: Jellyfin's id for it.
///
/// Jellyfin keeps a folder per name under its metadata folder and hashes
/// that folder's path relative to its data folder, lowercased (its
/// `EnableNormalizedItemByNameIds` default), behind the type's name. This
/// assumes the metadata folder was in its default place.
#[must_use]
pub fn name_id(kind: ItemKind, name: &str) -> JfId {
    JfId::for_item(kind.type_full_name(), &by_name_key(kind, name), true)
}

/// The id Jellyfin gives a year (`/Years/{year}`).
#[must_use]
pub fn year_id(year: i32) -> JfId {
    JfId::for_item(
        "MediaBrowser.Controller.Entities.Year",
        &format!("metadata\\Year\\{year}"),
        true,
    )
}

/// `metadata\<Folder>\<valid file name>`, as Jellyfin's `GetPath` builds it
/// for each by-name type.
fn by_name_key(kind: ItemKind, name: &str) -> String {
    let file = valid_filename(name);
    let file = file.trim().trim_end_matches('.');
    let folder = match kind {
        ItemKind::Person => {
            // People are spread over subfolders by their first letter or
            // digit. .NET looks at UTF-16 units, so only BMP characters
            // qualify.
            let first = file
                .chars()
                .find(|c| u32::from(*c) <= 0xFFFF && c.is_alphanumeric());
            return match first {
                Some(c) => format!("metadata\\People\\{c}\\{file}"),
                None => join("metadata\\People", file),
            };
        }
        ItemKind::Genre => "Genre",
        ItemKind::MusicGenre => "MusicGenre",
        ItemKind::Studio => "Studio",
        ItemKind::MusicArtist => "artists",
        _ => "Year",
    };
    join(&format!("metadata\\{folder}"), file)
}

/// .NET's `Path.Combine`: an empty part adds nothing.
fn join(dir: &str, file: &str) -> String {
    if file.is_empty() {
        dir.to_owned()
    } else {
        format!("{dir}\\{file}")
    }
}

/// Jellyfin's `GetValidFilename`: characters that can't be in a file name
/// become spaces.
fn valid_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if u32::from(c) < 32
                || matches!(c, '"' | '<' | '>' | '|' | ':' | '*' | '?' | '\\' | '/')
            {
                ' '
            } else {
                c
            }
        })
        .collect()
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
    /// Leave out people credited only in these roles.
    pub exclude_person_types: Vec<String>,
    /// Leave out names that appear only on items of these kinds.
    pub exclude_item_kinds: Vec<ItemKind>,
    /// Only names on this item (its cast, genres or studios).
    pub appears_in: Option<JfId>,
    /// Names starting with this, before it, or from it on (the alphabet
    /// picker), case-insensitive.
    pub starts_with: Option<String>,
    pub less_than: Option<String>,
    pub starts_with_or_greater: Option<String>,
    /// Only names this user has (or hasn't) marked as a favourite.
    pub favorite: Option<(JfId, bool)>,
    pub start_index: u32,
    pub limit: Option<u32>,
}

impl Db {
    /// Names of one kind on visible items, sorted, with the total count.
    /// Reads `item_names`, which triggers keep in step with the items'
    /// metadata.
    pub async fn names(&self, kind: ItemKind, nq: &NameQuery) -> Result<(Vec<String>, u64)> {
        if source(kind).is_none() {
            return Ok((Vec::new(), 0));
        }
        let mut q = QueryBuilder::new(
            "WITH found AS (SELECT min(n.name) AS name, n.lname AS k
             FROM item_names n
             WHERE n.kind = ",
        );
        // The item's kind, library and extra-ness are copied onto
        // item_names, so this reads an index and never the items.
        q.push_bind(kind.as_str()).push(" AND n.is_extra = 0");
        if let Some(libs) = &nq.library_ids {
            q.push(" AND n.library_id IN (");
            let mut sep = q.separated(", ");
            sep.push("NULL");
            for l in libs {
                sep.push_bind(l.to_n());
            }
            q.push(")");
        }
        if !nq.item_kinds.is_empty() {
            q.push(" AND n.item_kind IN (");
            let mut sep = q.separated(", ");
            for k in &nq.item_kinds {
                sep.push_bind(k.as_str());
            }
            q.push(")");
        }
        if kind == ItemKind::Person && !nq.person_types.is_empty() {
            q.push(" AND n.person_type IN (");
            let mut sep = q.separated(", ");
            for t in &nq.person_types {
                sep.push_bind(t.as_str());
            }
            q.push(")");
        }
        if kind == ItemKind::Person && !nq.exclude_person_types.is_empty() {
            q.push(" AND COALESCE(n.person_type, '') NOT IN (");
            let mut sep = q.separated(", ");
            for t in &nq.exclude_person_types {
                sep.push_bind(t.as_str());
            }
            q.push(")");
        }
        if !nq.exclude_item_kinds.is_empty() {
            q.push(" AND n.item_kind NOT IN (");
            let mut sep = q.separated(", ");
            for k in &nq.exclude_item_kinds {
                sep.push_bind(k.as_str());
            }
            q.push(")");
        }
        if let Some(item) = nq.appears_in {
            q.push(" AND n.item_id = ").push_bind(item.to_n());
        }
        if let Some(s) = &nq.search {
            q.push(" AND instr(n.lname, ")
                .push_bind(s.to_lowercase())
                .push(") > 0");
        }
        if let Some(s) = &nq.starts_with {
            q.push(" AND substr(n.lname, 1, ")
                .push_bind(i64::try_from(s.chars().count()).unwrap_or(i64::MAX))
                .push(") = ")
                .push_bind(s.to_lowercase());
        }
        if let Some(s) = &nq.less_than {
            q.push(" AND n.lname < ").push_bind(s.to_lowercase());
        }
        if let Some(s) = &nq.starts_with_or_greater {
            q.push(" AND n.lname >= ").push_bind(s.to_lowercase());
        }
        if let Some((user, want)) = nq.favorite {
            q.push(if want { " AND " } else { " AND NOT " });
            q.push(
                "EXISTS (SELECT 1 FROM user_item_data u JOIN names nm ON nm.id = u.item_id \
                 WHERE nm.kind = n.kind AND lower(nm.name) = n.lname AND u.is_favorite = 1 \
                 AND u.user_id = ",
            )
            .push_bind(user.to_n())
            .push(")");
        }
        q.push(" GROUP BY n.lname)");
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
            // Only the new ones: after a scan of a large library there are
            // tens of thousands of people, nearly all already recorded,
            // and the write lock is shared with playback state.
            let known: std::collections::HashSet<String> = self
                .json_rows_bound::<String>(
                    "SELECT json_group_array(id) FROM names WHERE kind = ?",
                    kind.as_str(),
                )
                .await?
                .into_iter()
                .collect();
            let new: Vec<String> = all
                .into_iter()
                .filter(|n| !known.contains(&name_id(kind, n).to_n()))
                .collect();
            if new.is_empty() {
                continue;
            }
            let mut tx = self.write_tx().await?;
            for name in new {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_jellyfin() {
        // Hashes of Jellyfin's by-name paths, computed independently.
        assert_eq!(
            name_id(ItemKind::Person, "Tom Hanks").to_n(),
            "f4a8fd97b64456407534a07c6c5bcd14"
        );
        assert_eq!(
            name_id(ItemKind::Genre, "Science Fiction").to_n(),
            "0430d514c35e1f158fa93f1eeb8361ea"
        );
        // A slash can't be in a folder name, so it becomes a space.
        assert_eq!(
            name_id(ItemKind::Studio, "AC/DC").to_n(),
            "1f8e4a85987e9b15121afcc16f3a2901"
        );
        // Case, surrounding space and a trailing period don't matter.
        assert_eq!(
            name_id(ItemKind::Genre, " science fiction. "),
            name_id(ItemKind::Genre, "Science Fiction")
        );
    }

    #[test]
    fn people_folders() {
        assert_eq!(
            by_name_key(ItemKind::Person, "'Weird Al' Yankovic"),
            "metadata\\People\\W\\'Weird Al' Yankovic"
        );
        assert_eq!(by_name_key(ItemKind::Person, "???"), "metadata\\People");
    }

    #[tokio::test]
    async fn name_lists_follow_metadata() {
        let db = Db::open_in_memory().await.unwrap();
        let id = JfId::new_random();
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, metadata, created_at, updated_at)
             VALUES (?, 'Movie', 'Alien', 'alien', ?, '', '')",
        )
        .bind(id.to_n())
        .bind(
            serde_json::json!({
                "People": [{"Name": "Sigourney Weaver", "Type": "Actor"}, {"Name": "Ridley Scott", "Type": "Director"}],
                "Genres": ["Horror", "horror", "Science Fiction"],
                "Studios": "not a list"
            })
            .to_string(),
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let genres = db
            .names(ItemKind::Genre, &NameQuery::default())
            .await
            .unwrap();
        assert_eq!(genres.1, 2);
        let directors = NameQuery {
            person_types: vec!["Director".into()],
            ..NameQuery::default()
        };
        assert_eq!(
            db.names(ItemKind::Person, &directors).await.unwrap().0,
            ["Ridley Scott"]
        );
        sqlx::query("UPDATE items SET metadata = ? WHERE id = ?")
            .bind(serde_json::json!({"Genres": ["Drama"]}).to_string())
            .bind(id.to_n())
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(
            db.names(ItemKind::Genre, &NameQuery::default())
                .await
                .unwrap()
                .0,
            ["Drama"]
        );
        assert_eq!(
            db.names(ItemKind::Person, &NameQuery::default())
                .await
                .unwrap()
                .1,
            0
        );
        // Names follow their item into an extra or another kind.
        let movies = NameQuery {
            item_kinds: vec![ItemKind::Movie],
            ..NameQuery::default()
        };
        assert_eq!(db.names(ItemKind::Genre, &movies).await.unwrap().1, 1);
        sqlx::query("UPDATE items SET kind = 'Series' WHERE id = ?")
            .bind(id.to_n())
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(db.names(ItemKind::Genre, &movies).await.unwrap().1, 0);
        sqlx::query("UPDATE items SET owner_id = id WHERE id = ?")
            .bind(id.to_n())
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(
            db.names(ItemKind::Genre, &NameQuery::default())
                .await
                .unwrap()
                .1,
            0
        );
        sqlx::query("DELETE FROM items")
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(
            db.names(ItemKind::Genre, &NameQuery::default())
                .await
                .unwrap()
                .1,
            0
        );
    }
}
