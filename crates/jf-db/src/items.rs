//! Reading library items.

use chrono::{DateTime, NaiveDate, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use sqlx::{FromRow, QueryBuilder, Sqlite};

use crate::{Db, Result, parse_time};

/// A library item as stored.
#[derive(Debug, Clone)]
pub struct Item {
    pub id: JfId,
    pub kind: ItemKind,
    pub parent_id: Option<JfId>,
    pub library_id: Option<JfId>,
    pub series_id: Option<JfId>,
    pub season_id: Option<JfId>,
    pub owner_id: Option<JfId>,
    pub primary_version_id: Option<JfId>,
    pub extra_type: Option<String>,
    pub name: String,
    pub sort_name: String,
    pub path: Option<String>,
    pub is_folder: bool,
    pub is_virtual: bool,
    pub video_type: Option<String>,
    pub additional_parts: Vec<String>,
    pub original_title: Option<String>,
    pub forced_sort_name: Option<String>,
    pub overview: Option<String>,
    pub tagline: Option<String>,
    pub official_rating: Option<String>,
    pub community_rating: Option<f64>,
    pub critic_rating: Option<f64>,
    pub production_year: Option<i32>,
    pub premiere_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub index_number: Option<i32>,
    pub index_number_end: Option<i32>,
    pub parent_index_number: Option<i32>,
    pub run_time_ticks: Option<i64>,
    /// Genres, studios, tags, people, provider ids and the like.
    pub metadata: serde_json::Value,
    pub container: Option<String>,
    pub size: Option<i64>,
    pub file_modified_at: Option<DateTime<Utc>>,
    /// ffprobe result.
    pub media_info: Option<serde_json::Value>,
    /// Fields kept from metadata refreshes; `All` locks everything.
    pub locked_fields: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// A track's album.
    pub album_id: Option<JfId>,
    /// A lyrics file next to a track.
    pub lyric_path: Option<String>,
}

#[derive(FromRow)]
struct ItemRow {
    id: String,
    kind: String,
    parent_id: Option<String>,
    library_id: Option<String>,
    series_id: Option<String>,
    season_id: Option<String>,
    owner_id: Option<String>,
    primary_version_id: Option<String>,
    extra_type: Option<String>,
    name: String,
    sort_name: String,
    path: Option<String>,
    is_folder: i64,
    is_virtual: i64,
    video_type: Option<String>,
    additional_parts: Option<String>,
    original_title: Option<String>,
    forced_sort_name: Option<String>,
    overview: Option<String>,
    tagline: Option<String>,
    official_rating: Option<String>,
    community_rating: Option<f64>,
    critic_rating: Option<f64>,
    production_year: Option<i64>,
    premiere_date: Option<String>,
    end_date: Option<String>,
    index_number: Option<i64>,
    index_number_end: Option<i64>,
    parent_index_number: Option<i64>,
    run_time_ticks: Option<i64>,
    metadata: Option<String>,
    container: Option<String>,
    size: Option<i64>,
    file_modified_at: Option<String>,
    media_info: Option<String>,
    locked_fields: Option<String>,
    created_at: String,
    updated_at: String,
    album_id: Option<String>,
    lyric_path: Option<String>,
}

pub(crate) const ITEM_COLUMNS: &str = "i.id, i.kind, i.parent_id, i.library_id, i.series_id,
    i.season_id, i.owner_id, i.primary_version_id, i.extra_type, i.name, i.sort_name, i.path,
    i.is_folder, i.is_virtual, i.video_type, i.additional_parts, i.original_title,
    i.forced_sort_name, i.overview, i.tagline, i.official_rating, i.community_rating,
    i.critic_rating, i.production_year, i.premiere_date, i.end_date, i.index_number,
    i.index_number_end, i.parent_index_number, i.run_time_ticks, i.metadata, i.container,
    i.size, i.file_modified_at, i.media_info, i.locked_fields, i.created_at, i.updated_at,
    i.album_id, i.lyric_path";

fn id(s: Option<String>) -> Option<JfId> {
    s.and_then(|s| s.parse().ok())
}

fn int(v: Option<i64>) -> Option<i32> {
    v.and_then(|v| i32::try_from(v).ok())
}

fn date(s: Option<String>) -> Option<NaiveDate> {
    s.and_then(|s| s.get(..10).and_then(|d| d.parse().ok()))
}

impl From<ItemRow> for Item {
    fn from(r: ItemRow) -> Self {
        Self {
            id: r.id.parse().unwrap_or_default(),
            kind: r.kind.parse().unwrap_or(ItemKind::Folder),
            parent_id: id(r.parent_id),
            library_id: id(r.library_id),
            series_id: id(r.series_id),
            season_id: id(r.season_id),
            owner_id: id(r.owner_id),
            primary_version_id: id(r.primary_version_id),
            extra_type: r.extra_type,
            name: r.name,
            sort_name: r.sort_name,
            path: r.path,
            is_folder: r.is_folder != 0,
            is_virtual: r.is_virtual != 0,
            video_type: r.video_type,
            additional_parts: r
                .additional_parts
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            original_title: r.original_title,
            forced_sort_name: r.forced_sort_name,
            overview: r.overview,
            tagline: r.tagline,
            official_rating: r.official_rating,
            community_rating: r.community_rating,
            critic_rating: r.critic_rating,
            production_year: int(r.production_year),
            premiere_date: date(r.premiere_date),
            end_date: date(r.end_date),
            index_number: int(r.index_number),
            index_number_end: int(r.index_number_end),
            parent_index_number: int(r.parent_index_number),
            run_time_ticks: r.run_time_ticks,
            metadata: r
                .metadata
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or(serde_json::Value::Null),
            container: r.container,
            size: r.size,
            file_modified_at: r.file_modified_at.as_deref().map(parse_time),
            media_info: r.media_info.and_then(|s| serde_json::from_str(&s).ok()),
            locked_fields: r
                .locked_fields
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            created_at: parse_time(&r.created_at),
            updated_at: parse_time(&r.updated_at),
            album_id: id(r.album_id),
            lyric_path: r.lyric_path,
        }
    }
}

/// Sort keys, as Jellyfin's `ItemSortBy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemSort {
    SortName,
    Name,
    PremiereDate,
    ProductionYear,
    DateCreated,
    CommunityRating,
    CriticRating,
    Runtime,
    /// Season then episode number.
    IndexNumber,
    ParentIndexNumber,
    Random,
    /// The user's last play time (needs `ItemQuery::user_id`).
    DatePlayed,
    PlayCount,
    /// A track's album name.
    Album,
    /// The first album artist.
    AlbumArtist,
    /// The first artist.
    Artist,
}

impl ItemSort {
    /// Parse a Jellyfin `SortBy` value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "sortname" => Self::SortName,
            "name" => Self::Name,
            "premieredate" => Self::PremiereDate,
            "productionyear" => Self::ProductionYear,
            "datecreated" => Self::DateCreated,
            "communityrating" => Self::CommunityRating,
            "criticrating" => Self::CriticRating,
            "runtime" => Self::Runtime,
            "indexnumber" => Self::IndexNumber,
            "parentindexnumber" => Self::ParentIndexNumber,
            "random" => Self::Random,
            "dateplayed" => Self::DatePlayed,
            "playcount" => Self::PlayCount,
            "album" => Self::Album,
            "albumartist" => Self::AlbumArtist,
            "artist" => Self::Artist,
            _ => return None,
        })
    }

    fn sql(self) -> &'static str {
        match self {
            // Jellyfin's sort name for a track starts with its disc and
            // track numbers (`Audio.CreateSortName`), so "play artist"
            // queues each album in track order.
            Self::SortName => {
                "COALESCE(i.forced_sort_name, CASE WHEN i.kind = 'Audio' THEN
                    CASE WHEN i.parent_index_number IS NULL THEN ''
                         ELSE printf('%04d - ', i.parent_index_number) END ||
                    CASE WHEN i.index_number IS NULL THEN ''
                         ELSE printf('%04d - ', i.index_number) END || i.sort_name
                 ELSE i.sort_name END)"
            }
            Self::Name => "i.name",
            Self::PremiereDate => "i.premiere_date",
            Self::ProductionYear => "i.production_year",
            Self::DateCreated => "i.created_at",
            Self::CommunityRating => "i.community_rating",
            Self::CriticRating => "i.critic_rating",
            Self::Runtime => "i.run_time_ticks",
            Self::IndexNumber => "i.index_number",
            Self::ParentIndexNumber => "i.parent_index_number",
            Self::Random => "random()",
            Self::DatePlayed => "u.last_played_at",
            Self::PlayCount => "u.play_count",
            Self::Album => "lower(json_extract(i.metadata, '$.Album'))",
            Self::AlbumArtist => "lower(json_extract(i.metadata, '$.AlbumArtists[0]'))",
            Self::Artist => "lower(json_extract(i.metadata, '$.Artists[0]'))",
        }
    }
}

/// Filters for listing items, after Jellyfin's `/Items` query.
#[derive(Debug, Clone, Default)]
pub struct ItemQuery {
    /// Direct children of this item, or all descendants with `recursive`.
    pub parent_id: Option<JfId>,
    pub recursive: bool,
    pub ids: Vec<JfId>,
    pub include_kinds: Vec<ItemKind>,
    pub exclude_kinds: Vec<ItemKind>,
    pub is_folder: Option<bool>,
    pub series_id: Option<JfId>,
    pub season_id: Option<JfId>,
    pub parent_index_number: Option<i32>,
    /// Case-insensitive name substring.
    pub search_term: Option<String>,
    /// Names starting with this (case-insensitive).
    pub name_starts_with: Option<String>,
    /// Sort name before this (the alphabet picker's "before S").
    pub name_less_than: Option<String>,
    /// Sort name from this on.
    pub name_starts_with_or_greater: Option<String>,
    pub years: Vec<i32>,
    /// Items with any of these genres (case-insensitive).
    pub genres: Vec<String>,
    /// Items with any of these people (by name, case-insensitive).
    pub people: Vec<String>,
    /// Items from any of these studios (case-insensitive).
    pub studios: Vec<String>,
    /// Items with any of these official ratings.
    pub official_ratings: Vec<String>,
    /// Only items added after this time.
    pub min_date_created: Option<chrono::DateTime<chrono::Utc>>,
    /// Only libraries the user may see; `None` means all.
    pub library_ids: Option<Vec<JfId>>,
    /// The user whose played state, favourites and resume points filter
    /// and sort.
    pub user_id: Option<JfId>,
    pub is_played: Option<bool>,
    pub is_favorite: Option<bool>,
    pub is_resumable: bool,
    /// Include alternate versions and extras (normally hidden).
    pub include_hidden: bool,
    /// Leave out virtual (folderless) seasons.
    pub exclude_virtual: bool,
    /// Items with any of these as an artist or album artist.
    pub artist_ids: Vec<JfId>,
    pub album_artist_ids: Vec<JfId>,
    /// Items with any of these as an artist but not as album artist.
    pub contributing_artist_ids: Vec<JfId>,
    /// Tracks of these albums.
    pub album_ids: Vec<JfId>,
    /// Only items that something in scope links to (artists, music genres).
    pub linked: Option<LinkedFilter>,
    pub sort: Vec<(ItemSort, bool)>,
    pub start_index: u32,
    pub limit: Option<u32>,
}

/// Items named by links from other items: the artists or genres in use.
#[derive(Debug, Clone, Default)]
pub struct LinkedFilter {
    pub link_types: Vec<crate::LinkType>,
    /// Count links only from items in these libraries; `None` means all.
    pub library_ids: Option<Vec<JfId>>,
}

fn push_ids<'a>(q: &mut QueryBuilder<'a, Sqlite>, ids: &'a [JfId]) {
    q.push("(");
    let mut sep = q.separated(", ");
    for id in ids {
        sep.push_bind(id.to_n());
    }
    q.push(")");
}

fn push_where(q: &mut QueryBuilder<'_, Sqlite>, first: &mut bool) {
    q.push(if *first { " WHERE " } else { " AND " });
    *first = false;
}

impl ItemQuery {
    fn build<'a>(&'a self, q: &mut QueryBuilder<'a, Sqlite>, parent: Option<&'a Item>) {
        let mut first = true;
        if !self.include_hidden && self.ids.is_empty() {
            push_where(q, &mut first);
            q.push("i.owner_id IS NULL AND i.primary_version_id IS NULL");
        }
        if let Some(p) = parent {
            push_where(q, &mut first);
            if p.kind == ItemKind::BoxSet {
                // A collection's children are its members.
                q.push("i.id IN (SELECT item_id FROM collection_items WHERE collection_id = ")
                    .push_bind(p.id.to_n())
                    .push(")");
            } else if !self.recursive {
                q.push("i.parent_id = ").push_bind(p.id.to_n());
            } else {
                match p.kind {
                    ItemKind::CollectionFolder => {
                        q.push("i.library_id = ").push_bind(p.id.to_n());
                    }
                    ItemKind::Series => {
                        q.push("i.series_id = ").push_bind(p.id.to_n());
                    }
                    ItemKind::Season => {
                        q.push("i.season_id = ").push_bind(p.id.to_n());
                    }
                    _ => match &p.path {
                        Some(path) => {
                            q.push("i.library_id = ")
                                .push_bind(p.library_id.map(|l| l.to_n()))
                                .push(" AND substr(i.path, 1, ")
                                // SQLite's substr counts characters, not bytes.
                                .push_bind(
                                    i64::try_from(path.chars().count() + 1).unwrap_or(i64::MAX),
                                )
                                .push(") = ")
                                .push_bind(format!("{path}/"));
                        }
                        None => {
                            q.push("i.parent_id = ").push_bind(p.id.to_n());
                        }
                    },
                }
            }
        }
        if !self.ids.is_empty() {
            push_where(q, &mut first);
            q.push("i.id IN (");
            let mut sep = q.separated(", ");
            for id in &self.ids {
                sep.push_bind(id.to_n());
            }
            q.push(")");
        }
        if !self.include_kinds.is_empty() {
            push_where(q, &mut first);
            q.push("i.kind IN (");
            let mut sep = q.separated(", ");
            for k in &self.include_kinds {
                sep.push_bind(k.as_str());
            }
            q.push(")");
        }
        if !self.exclude_kinds.is_empty() {
            push_where(q, &mut first);
            q.push("i.kind NOT IN (");
            let mut sep = q.separated(", ");
            for k in &self.exclude_kinds {
                sep.push_bind(k.as_str());
            }
            q.push(")");
        }
        if let Some(f) = self.is_folder {
            push_where(q, &mut first);
            q.push("i.is_folder = ").push_bind(f);
        }
        if let Some(s) = self.series_id {
            push_where(q, &mut first);
            q.push("i.series_id = ").push_bind(s.to_n());
        }
        if let Some(s) = self.season_id {
            push_where(q, &mut first);
            q.push("i.season_id = ").push_bind(s.to_n());
        }
        if let Some(n) = self.parent_index_number {
            push_where(q, &mut first);
            q.push("i.parent_index_number = ").push_bind(n);
        }
        if let Some(t) = &self.search_term {
            push_where(q, &mut first);
            q.push("(i.name LIKE ")
                .push_bind(format!("%{}%", escape_like(t)))
                .push(" ESCAPE '\\' OR i.original_title LIKE ")
                .push_bind(format!("%{}%", escape_like(t)))
                .push(" ESCAPE '\\')");
        }
        if let Some(t) = &self.name_starts_with {
            push_where(q, &mut first);
            q.push("i.sort_name LIKE ")
                .push_bind(format!("{}%", escape_like(&t.to_lowercase())))
                .push(" ESCAPE '\\'");
        }
        if let Some(t) = &self.name_less_than {
            push_where(q, &mut first);
            q.push("i.sort_name < ").push_bind(t.to_lowercase());
        }
        if let Some(t) = &self.name_starts_with_or_greater {
            push_where(q, &mut first);
            q.push("i.sort_name >= ").push_bind(t.to_lowercase());
        }
        if !self.years.is_empty() {
            push_where(q, &mut first);
            q.push("i.production_year IN (");
            let mut sep = q.separated(", ");
            for y in &self.years {
                sep.push_bind(*y);
            }
            q.push(")");
        }
        if !self.genres.is_empty() {
            push_where(q, &mut first);
            q.push("EXISTS (SELECT 1 FROM json_each(i.metadata, '$.Genres') g WHERE lower(g.value) IN (");
            let mut sep = q.separated(", ");
            for g in &self.genres {
                sep.push_bind(g.to_lowercase());
            }
            q.push("))");
        }
        if !self.people.is_empty() {
            push_where(q, &mut first);
            q.push(
                "EXISTS (SELECT 1 FROM json_each(i.metadata, '$.People') p \
                 WHERE lower(json_extract(p.value, '$.Name')) IN (",
            );
            let mut sep = q.separated(", ");
            for p in &self.people {
                sep.push_bind(p.to_lowercase());
            }
            q.push("))");
        }
        if !self.studios.is_empty() {
            push_where(q, &mut first);
            q.push(
                "EXISTS (SELECT 1 FROM json_each(i.metadata, '$.Studios') s \
                 WHERE lower(s.value) IN (",
            );
            let mut sep = q.separated(", ");
            for s in &self.studios {
                sep.push_bind(s.to_lowercase());
            }
            q.push("))");
        }
        if !self.official_ratings.is_empty() {
            push_where(q, &mut first);
            q.push("i.official_rating IN (");
            let mut sep = q.separated(", ");
            for r in &self.official_ratings {
                sep.push_bind(r.as_str());
            }
            q.push(")");
        }
        if let Some(t) = self.min_date_created {
            push_where(q, &mut first);
            q.push("i.created_at > ")
                .push_bind(t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
        }
        for (ids, types, negate) in [
            (&self.artist_ids, "'Artist', 'AlbumArtist'", None),
            (&self.album_artist_ids, "'AlbumArtist'", None),
            (
                &self.contributing_artist_ids,
                "'Artist'",
                Some("'AlbumArtist'"),
            ),
        ] {
            if ids.is_empty() {
                continue;
            }
            push_where(q, &mut first);
            q.push(format!(
                "EXISTS (SELECT 1 FROM item_links l WHERE l.item_id = i.id \
                 AND l.link_type IN ({types}) AND l.target_id IN "
            ));
            push_ids(q, ids);
            if let Some(not) = negate {
                q.push(format!(
                    " AND NOT EXISTS (SELECT 1 FROM item_links n WHERE n.item_id = i.id \
                     AND n.link_type = {not} AND n.target_id = l.target_id)"
                ));
            }
            q.push(")");
        }
        if !self.album_ids.is_empty() {
            push_where(q, &mut first);
            q.push("i.album_id IN ");
            push_ids(q, &self.album_ids);
        }
        if let Some(f) = &self.linked {
            push_where(q, &mut first);
            q.push(
                "i.id IN (SELECT l.target_id FROM item_links l \
                 JOIN items src ON src.id = l.item_id WHERE l.link_type IN (",
            );
            let mut sep = q.separated(", ");
            for t in &f.link_types {
                sep.push_bind(t.as_str());
            }
            q.push(")");
            if let Some(libs) = &f.library_ids {
                q.push(" AND src.library_id IN ");
                if libs.is_empty() {
                    q.push("(NULL)");
                } else {
                    push_ids(q, libs);
                }
            }
            q.push(")");
        }
        if let Some(libs) = &self.library_ids {
            push_where(q, &mut first);
            if libs.is_empty() {
                q.push("0");
            } else {
                // By-name artists and genres belong to no library.
                q.push(
                    "(i.library_id IS NULL AND i.kind IN ('MusicArtist', 'MusicGenre', 'Playlist') \
                     OR i.library_id IN (",
                );
                let mut sep = q.separated(", ");
                for l in libs {
                    sep.push_bind(l.to_n());
                }
                q.push(") OR i.id IN (");
                let mut sep = q.separated(", ");
                for l in libs {
                    sep.push_bind(l.to_n());
                }
                q.push("))");
            }
        }
        if let Some(u) = self.user_id {
            // Playlists only for their owner, the users they are shared
            // with, or everyone when public.
            push_where(q, &mut first);
            q.push(
                "(i.kind != 'Playlist' OR EXISTS (SELECT 1 FROM playlists pl WHERE pl.id = i.id \
                 AND (pl.is_public = 1 OR pl.owner_user_id = ",
            )
            .push_bind(u.to_n())
            .push(
                " OR EXISTS (SELECT 1 FROM playlist_shares ps WHERE ps.playlist_id = i.id \
                 AND ps.user_id = ",
            )
            .push_bind(u.to_n())
            .push("))))");
        }
        if self.exclude_virtual {
            push_where(q, &mut first);
            q.push("i.is_virtual = 0");
        }
        if self.user_id.is_some() {
            if let Some(played) = self.is_played {
                push_where(q, &mut first);
                if played {
                    q.push("COALESCE(u.played, 0) = 1");
                } else {
                    q.push("COALESCE(u.played, 0) = 0");
                }
            }
            if let Some(fav) = self.is_favorite {
                push_where(q, &mut first);
                q.push("COALESCE(u.is_favorite, 0) = ").push_bind(fav);
            }
            if self.is_resumable {
                push_where(q, &mut first);
                q.push("COALESCE(u.playback_position_ticks, 0) > 0");
            }
        }
    }
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn push_from<'a>(q: &mut QueryBuilder<'a, Sqlite>, user_id: Option<JfId>) {
    q.push(" FROM items i");
    if let Some(u) = user_id {
        q.push(" LEFT JOIN user_item_data u ON u.item_id = i.id AND u.user_id = ")
            .push_bind(u.to_n());
    }
}

impl Db {
    pub async fn item(&self, id: JfId) -> Result<Option<Item>> {
        let row: Option<ItemRow> = sqlx::query_as(&format!(
            "SELECT {ITEM_COLUMNS} FROM items i WHERE i.id = ?"
        ))
        .bind(id.to_n())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Item::from))
    }

    pub async fn item_by_path(&self, path: &str) -> Result<Option<Item>> {
        let row: Option<ItemRow> = sqlx::query_as(&format!(
            "SELECT {ITEM_COLUMNS} FROM items i WHERE i.path = ?"
        ))
        .bind(path)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Item::from))
    }

    /// Items matching `query`, and the total count ignoring paging.
    pub async fn query_items(&self, query: &ItemQuery) -> Result<(Vec<Item>, u64)> {
        let parent = match query.parent_id {
            Some(p) => match self.item(p).await? {
                Some(item) => Some(item),
                None => return Ok((Vec::new(), 0)),
            },
            None => None,
        };

        let mut count = QueryBuilder::<Sqlite>::new("SELECT COUNT(*)");
        push_from(&mut count, query.user_id);
        query.build(&mut count, parent.as_ref());
        let (total,): (i64,) = count.build_query_as().fetch_one(&self.pool).await?;

        let mut q = QueryBuilder::<Sqlite>::new(format!("SELECT {ITEM_COLUMNS}"));
        push_from(&mut q, query.user_id);
        query.build(&mut q, parent.as_ref());
        q.push(" ORDER BY ");
        let sorts: Vec<(ItemSort, bool)> = if query.sort.is_empty() {
            vec![(ItemSort::SortName, false)]
        } else {
            query.sort.clone()
        };
        for (n, (s, desc)) in sorts.iter().enumerate() {
            if n > 0 {
                q.push(", ");
            }
            let col = match s {
                ItemSort::DatePlayed | ItemSort::PlayCount if query.user_id.is_none() => {
                    ItemSort::SortName.sql()
                }
                ItemSort::IndexNumber => {
                    // Seasons and episodes in order, unnumbered last.
                    q.push("i.parent_index_number IS NULL, i.parent_index_number")
                        .push(if *desc { " DESC" } else { "" })
                        .push(", i.index_number IS NULL, ");
                    "i.index_number"
                }
                other => other.sql(),
            };
            q.push(col).push(if *desc { " DESC" } else { "" });
        }
        q.push(", i.sort_name, i.id");
        if let Some(limit) = query.limit {
            q.push(" LIMIT ").push_bind(i64::from(limit));
        } else {
            q.push(" LIMIT -1");
        }
        q.push(" OFFSET ").push_bind(i64::from(query.start_index));
        let rows: Vec<ItemRow> = q.build_query_as().fetch_all(&self.pool).await?;
        Ok((
            rows.into_iter().map(Item::from).collect(),
            u64::try_from(total).unwrap_or(0),
        ))
    }

    /// Extras owned by an item, by type then name.
    pub async fn extras(&self, owner: JfId) -> Result<Vec<Item>> {
        let rows: Vec<ItemRow> = sqlx::query_as(&format!(
            "SELECT {ITEM_COLUMNS} FROM items i WHERE i.owner_id = ? ORDER BY i.extra_type, i.sort_name"
        ))
        .bind(owner.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Item::from).collect())
    }

    /// `MergeVersions`: make `alternates` (and their own alternates)
    /// versions of `primary`, kept across rescans.
    pub async fn merge_versions(&self, primary: JfId, alternates: &[JfId]) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let p = primary.to_n();
        // The primary is nobody's alternate any more.
        sqlx::query("UPDATE items SET primary_version_id = NULL WHERE id = ?")
            .bind(&p)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM version_links WHERE alt_id = ?")
            .bind(&p)
            .execute(&mut *tx)
            .await?;
        for alt in alternates.iter().filter(|a| **a != primary) {
            let a = alt.to_n();
            // Its alternates move along with it.
            for q in [
                "UPDATE items SET primary_version_id = ?1 WHERE primary_version_id = ?2 OR id = ?2",
                "UPDATE version_links SET primary_id = ?1 WHERE primary_id = ?2",
                "INSERT INTO version_links (alt_id, primary_id) VALUES (?2, ?1)
                 ON CONFLICT(alt_id) DO UPDATE SET primary_id = excluded.primary_id",
            ] {
                sqlx::query(q).bind(&p).bind(&a).execute(&mut *tx).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    /// `DELETE /Videos/{id}/AlternateSources`: undo merges into `primary`.
    /// Versions grouped by their file names come back on the next scan,
    /// as upstream's local alternate versions do.
    pub async fn split_versions(&self, primary: JfId) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let p = primary.to_n();
        sqlx::query(
            "UPDATE items SET primary_version_id = NULL
             WHERE id IN (SELECT alt_id FROM version_links WHERE primary_id = ?)",
        )
        .bind(&p)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM version_links WHERE primary_id = ?")
            .bind(&p)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Alternate versions of an item.
    pub async fn alternate_versions(&self, primary: JfId) -> Result<Vec<Item>> {
        let rows: Vec<ItemRow> = sqlx::query_as(&format!(
            "SELECT {ITEM_COLUMNS} FROM items i WHERE i.primary_version_id = ? ORDER BY i.path"
        ))
        .bind(primary.to_n())
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Item::from).collect())
    }

    /// Number of direct children of an item (hidden items excluded).
    pub async fn child_count(&self, parent: JfId) -> Result<u64> {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM items WHERE parent_id = ?
             AND owner_id IS NULL AND primary_version_id IS NULL",
        )
        .bind(parent.to_n())
        .fetch_one(&self.pool)
        .await?;
        Ok(u64::try_from(n).unwrap_or(0))
    }
}

impl Db {
    /// Rename an item as a metadata refresh would. For tests until the
    /// metadata writer lands.
    #[doc(hidden)]
    pub async fn set_item_metadata_for_test(&self, id: JfId, name: &str) -> Result<()> {
        sqlx::query(
            "UPDATE items SET name = ?, sort_name = ?, metadata_refreshed_at = ? WHERE id = ?",
        )
        .bind(name)
        .bind(jf_core::item::sort_name(name))
        .bind(crate::now())
        .bind(id.to_n())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}
