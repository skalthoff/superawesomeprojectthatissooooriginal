//! Music browsing: artists, album artists and music genres.
//!
//! Artists and genres are stored items (artist folders, or by-name items
//! made from tags), so these lists are ordinary item queries narrowed to
//! the ones tracks and albums in the caller's libraries link to.

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use jf_core::item::ItemKind;
use jf_db::{ItemQuery, LinkType, LinkedFilter};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::{DtoOptions, item_dtos};
use crate::query::Q;
use crate::routes::items::{Viewer, viewer};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/artists", get(artists))
        .route("/artists/albumartists", get(album_artists))
        .route("/artists/{name}", get(artist))
        .route("/musicgenres", get(music_genres))
        .route("/musicgenres/{name}", get(music_genre))
}

/// Libraries to count links from: the `ParentId` library if given and
/// visible, else every library the viewer may see.
async fn scope(s: &AppState, v: &Viewer, q: &Q) -> ApiResult<Option<Vec<jf_core::id::JfId>>> {
    if let Some(p) = q.id("ParentId")? {
        let lib = match s.db.item(p).await? {
            Some(i) if i.kind == ItemKind::CollectionFolder => i.id,
            Some(i) => i.library_id.ok_or(ApiError::NotFound)?,
            None => return Err(ApiError::NotFound),
        };
        if v.libraries.as_ref().is_some_and(|l| !l.contains(&lib)) {
            return Err(ApiError::NotFound);
        }
        return Ok(Some(vec![lib]));
    }
    Ok(v.libraries.clone())
}

async fn list(
    s: &AppState,
    auth: &Authed,
    q: &Q,
    kind: ItemKind,
    link_types: Vec<LinkType>,
) -> ApiResult<Json<Value>> {
    let v = viewer(auth, q.id("UserId")?)?;
    let filters: Vec<String> = q
        .list("Filters")
        .iter()
        .map(|f| f.to_ascii_lowercase())
        .collect();
    let favourite = if filters.iter().any(|f| f == "isfavorite") {
        Some(true)
    } else {
        q.bool("IsFavorite")
    };
    let sort = q
        .list("SortBy")
        .iter()
        .filter_map(|k| jf_db::ItemSort::parse(k))
        .map(|k| {
            let desc = q
                .str("SortOrder")
                .is_some_and(|o| o.eq_ignore_ascii_case("descending"));
            (k, desc)
        })
        .collect();
    let query = ItemQuery {
        recursive: true,
        include_kinds: vec![kind],
        search_term: q.str("SearchTerm").map(str::to_owned),
        name_starts_with: q.str("NameStartsWith").map(str::to_owned),
        name_less_than: q.str("NameLessThan").map(str::to_owned),
        name_starts_with_or_greater: q.str("NameStartsWithOrGreater").map(str::to_owned),
        ids: q.ids("Ids"),
        linked: Some(
            source_filters(
                s,
                q,
                LinkedFilter {
                    link_types,
                    library_ids: scope(s, &v, q).await?,
                    ..LinkedFilter::default()
                },
            )
            .await?,
        ),
        user_id: v.user,
        is_favorite: favourite,
        sort,
        start_index: q.int("StartIndex").unwrap_or(0),
        limit: q.int("Limit"),
        // Who links to an artist decides visibility, not its library.
        include_hidden: true,
        ..ItemQuery::default()
    };
    let (items, total) = s.db.query_items(&query).await?;
    let dtos = item_dtos(s, v.user, &items, &DtoOptions::from_query(q, v.is_admin)).await?;
    Ok(Json(json!({
        "Items": dtos,
        "TotalRecordCount": total,
        "StartIndex": query.start_index,
    })))
}

/// Genre, studio, person and rating filters on `/Artists` narrow the
/// tracks and albums the artists are credited on, as upstream does.
async fn source_filters(s: &AppState, q: &Q, mut f: LinkedFilter) -> ApiResult<LinkedFilter> {
    for id in q.ids("GenreIds") {
        match s.db.item(id).await? {
            // Music genres are stored items that tracks link to.
            Some(g) if g.kind == ItemKind::MusicGenre => f.source_genre_ids.push(g.id),
            _ => {
                if let Some((ItemKind::Genre, name)) = crate::routes::names::lookup(s, id).await? {
                    f.source_genres.push(name);
                }
            }
        }
    }
    f.source_genres.extend(q.list("Genres"));
    for id in q.ids("StudioIds") {
        if let Some((ItemKind::Studio, name)) = crate::routes::names::lookup(s, id).await? {
            f.source_studios.push(name);
        }
    }
    f.source_studios.extend(q.list("Studios"));
    for id in q.ids("PersonIds") {
        if let Some((ItemKind::Person, name)) = crate::routes::names::lookup(s, id).await? {
            f.source_people.push(name);
        }
    }
    f.source_people.extend(q.list("Person"));
    f.source_person_types = q.list("PersonTypes");
    f.source_min_community_rating = q.int("MinCommunityRating");
    // Ids that name nothing match nothing, rather than everything.
    let asked = !q.ids("GenreIds").is_empty()
        || !q.ids("StudioIds").is_empty()
        || !q.ids("PersonIds").is_empty();
    if asked
        && f.source_genre_ids.is_empty()
        && f.source_genres.is_empty()
        && f.source_studios.is_empty()
        && f.source_people.is_empty()
    {
        f.library_ids = Some(Vec::new());
    }
    Ok(f)
}

/// `/Artists`: everyone credited on a track or album.
async fn artists(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    list(
        &s,
        &auth,
        &q,
        ItemKind::MusicArtist,
        vec![LinkType::Artist, LinkType::AlbumArtist],
    )
    .await
}

/// `/Artists/AlbumArtists`: artists credited as album artist.
async fn album_artists(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    list(
        &s,
        &auth,
        &q,
        ItemKind::MusicArtist,
        vec![LinkType::AlbumArtist],
    )
    .await
}

/// Music genres, for `/Genres` asked about music only.
pub(crate) async fn music_genre_list(s: &AppState, auth: &Authed, q: &Q) -> ApiResult<Json<Value>> {
    list(s, auth, q, ItemKind::MusicGenre, vec![LinkType::Genre]).await
}

async fn music_genres(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    list(&s, &auth, &q, ItemKind::MusicGenre, vec![LinkType::Genre]).await
}

/// One artist or genre by name.
async fn by_name(
    s: &AppState,
    auth: &Authed,
    q: &Q,
    kind: ItemKind,
    name: &str,
) -> ApiResult<Json<Value>> {
    let v = viewer(auth, q.id("UserId")?)?;
    let id = jf_db::name_id(kind, name);
    let item = match s.db.item(id).await? {
        Some(i) => i,
        None => {
            // An artist folder of that name.
            let (found, _) =
                s.db.query_items(&ItemQuery {
                    recursive: true,
                    include_kinds: vec![kind],
                    search_term: Some(name.to_owned()),
                    library_ids: v.libraries.clone(),
                    ..ItemQuery::default()
                })
                .await?;
            found
                .into_iter()
                .find(|i| i.name.to_lowercase() == name.to_lowercase())
                .ok_or(ApiError::NotFound)?
        }
    };
    let mut dtos = item_dtos(
        s,
        v.user,
        std::slice::from_ref(&item),
        &DtoOptions::all(v.is_admin),
    )
    .await?;
    Ok(Json(dtos.pop().unwrap_or_default()))
}

async fn artist(
    State(s): State<AppState>,
    auth: Authed,
    Path(name): Path<String>,
    q: Q,
) -> ApiResult<Json<Value>> {
    by_name(&s, &auth, &q, ItemKind::MusicArtist, &name).await
}

async fn music_genre(
    State(s): State<AppState>,
    auth: Authed,
    Path(name): Path<String>,
    q: Q,
) -> ApiResult<Json<Value>> {
    by_name(&s, &auth, &q, ItemKind::MusicGenre, &name).await
}
