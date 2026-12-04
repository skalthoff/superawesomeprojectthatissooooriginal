//! People, studios and genres as browsable "items", and `/Search/Hints`.

use std::sync::atomic::Ordering;

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{ItemQuery, NameQuery};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::{DtoOptions, item_dtos, name_id};
use crate::query::Q;
use crate::routes::items::viewer;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/persons", get(persons))
        .route("/persons/{name}", get(person))
        .route("/studios", get(studios))
        .route("/studios/{name}", get(studio))
        .route("/genres/{name}", get(genre))
        .route("/search/hints", get(search_hints))
}

/// The person, genre or studio behind an id. Unknown ids trigger a re-read
/// of the names in use, at most once a minute.
pub(crate) async fn lookup(s: &AppState, id: JfId) -> ApiResult<Option<(ItemKind, String)>> {
    if let Some(found) = s.db.name_by_id(id).await? {
        return Ok(Some(found));
    }
    let now = chrono::Utc::now().timestamp();
    let last = s.names_synced.load(Ordering::Relaxed);
    if now - last < 60
        || s.names_synced
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return Ok(None);
    }
    s.db.sync_names().await?;
    Ok(s.db.name_by_id(id).await?)
}

/// A `BaseItemDto` for a name.
pub(crate) async fn name_dto(s: &AppState, kind: ItemKind, name: &str) -> Value {
    let server_id = s.settings().await.server_id;
    let id = name_id(kind, name);
    let mut tags = serde_json::Map::new();
    for img in s.db.name_images(id).await.unwrap_or_default() {
        if img.idx == 0 && img.image_type != "Backdrop" {
            tags.insert(
                img.image_type.clone(),
                crate::item_dto::image_tag(&img).into(),
            );
        }
    }
    json!({
        "Name": name,
        "ServerId": server_id,
        "Id": name_id(kind, name),
        "Type": kind.as_str(),
        "IsFolder": kind != ItemKind::Person,
        "ImageTags": tags,
        "BackdropImageTags": [],
        "ImageBlurHashes": {},
        "LocationType": "FileSystem",
        "MediaType": "Unknown",
        "UserData": { "PlaybackPositionTicks": 0, "PlayCount": 0, "IsFavorite": false, "Played": false, "Key": name },
    })
}

/// Turn `PersonIds`, `StudioIds` and `GenreIds` into name filters. False
/// when an id is unknown, which matches nothing.
pub(crate) async fn apply_id_filters(
    s: &AppState,
    q: &Q,
    query: &mut ItemQuery,
) -> ApiResult<bool> {
    for (ids, kind) in [
        (q.ids("PersonIds"), ItemKind::Person),
        (q.ids("StudioIds"), ItemKind::Studio),
        (q.ids("GenreIds"), ItemKind::Genre),
    ] {
        if ids.is_empty() {
            continue;
        }
        let mut names = Vec::new();
        for id in ids {
            if let Some((k, n)) = lookup(s, id).await?
                && k == kind
            {
                names.push(n);
            } else if kind == ItemKind::Genre
                && let Some(g) = s.db.item(id).await?
                && g.kind == ItemKind::MusicGenre
            {
                // Music genres are stored items.
                names.push(g.name);
            }
        }
        if names.is_empty() {
            return Ok(false);
        }
        match kind {
            ItemKind::Person => query.people.extend(names),
            ItemKind::Studio => query.studios.extend(names),
            _ => query.genres.extend(names),
        }
        // A person or studio's items are found across the library.
        if query.parent_id.is_none() {
            query.recursive = true;
        }
    }
    // An artist's or album's tracks are found across the library too.
    if query.parent_id.is_none()
        && !(query.artist_ids.is_empty()
            && query.album_artist_ids.is_empty()
            && query.contributing_artist_ids.is_empty()
            && query.album_ids.is_empty())
    {
        query.recursive = true;
    }
    Ok(true)
}

fn kinds(q: &Q, name: &str) -> Vec<ItemKind> {
    q.list(name).iter().filter_map(|k| k.parse().ok()).collect()
}

async fn list_names(s: &AppState, auth: &Authed, q: &Q, kind: ItemKind) -> ApiResult<Json<Value>> {
    let v = viewer(auth, q.id("UserId")?)?;
    let favourite = if q
        .list("Filters")
        .iter()
        .any(|f| f.eq_ignore_ascii_case("IsFavorite"))
    {
        Some(true)
    } else {
        q.bool("IsFavorite")
    };
    let nq = NameQuery {
        search: q.str("SearchTerm").map(str::to_owned),
        starts_with: q.str("NameStartsWith").map(str::to_owned),
        less_than: q.str("NameLessThan").map(str::to_owned),
        starts_with_or_greater: q.str("NameStartsWithOrGreater").map(str::to_owned),
        library_ids: v.libraries.clone(),
        item_kinds: kinds(q, "IncludeItemTypes"),
        exclude_item_kinds: kinds(q, "ExcludeItemTypes"),
        person_types: q.list("PersonTypes"),
        exclude_person_types: q.list("ExcludePersonTypes"),
        appears_in: q.id("AppearsInItemId")?,
        favorite: v.user.zip(favourite),
        start_index: q.int("StartIndex").unwrap_or(0),
        limit: q.int("Limit"),
    };
    let (names, total) = s.db.names(kind, &nq).await?;
    let mut items = Vec::with_capacity(names.len());
    for n in &names {
        items.push(name_dto(s, kind, n).await);
    }
    Ok(Json(json!({
        "Items": items,
        "TotalRecordCount": total,
        "StartIndex": nq.start_index,
    })))
}

async fn persons(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    list_names(&s, &auth, &q, ItemKind::Person).await
}

async fn studios(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    list_names(&s, &auth, &q, ItemKind::Studio).await
}

/// One name, if it is used on an item the caller can see.
async fn one(s: &AppState, auth: &Authed, kind: ItemKind, name: &str) -> ApiResult<Json<Value>> {
    let v = viewer(auth, None)?;
    let nq = NameQuery {
        search: Some(name.to_owned()),
        library_ids: v.libraries.clone(),
        ..NameQuery::default()
    };
    let (names, _) = s.db.names(kind, &nq).await?;
    let found = names
        .into_iter()
        .find(|n| n.eq_ignore_ascii_case(name) || n.to_lowercase() == name.to_lowercase())
        .ok_or(ApiError::NotFound)?;
    Ok(Json(name_dto(s, kind, &found).await))
}

async fn person(
    State(s): State<AppState>,
    auth: Authed,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    one(&s, &auth, ItemKind::Person, &name).await
}

async fn studio(
    State(s): State<AppState>,
    auth: Authed,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    one(&s, &auth, ItemKind::Studio, &name).await
}

async fn genre(
    State(s): State<AppState>,
    auth: Authed,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    one(&s, &auth, ItemKind::Genre, &name).await
}

/// `/Search/Hints`: items whose name matches, plus matching people.
async fn search_hints(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let term = q
        .str("SearchTerm")
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ApiError::BadRequest("SearchTerm is required".into()))?;
    let limit: u32 = q.int("Limit").unwrap_or(20);
    let start: u32 = q.int("StartIndex").unwrap_or(0);
    let include = kinds(&q, "IncludeItemTypes");
    let want = |k: ItemKind| include.is_empty() || include.contains(&k);
    let mut query = ItemQuery {
        recursive: true,
        parent_id: q.id("ParentId")?,
        search_term: Some(term.to_owned()),
        include_kinds: include
            .iter()
            .copied()
            .filter(|k| !matches!(k, ItemKind::Person | ItemKind::Genre | ItemKind::Studio))
            .collect(),
        exclude_kinds: kinds(&q, "ExcludeItemTypes"),
        library_ids: v.libraries.clone(),
        user_id: v.user,
        sort: vec![(jf_db::ItemSort::SortName, false)],
        limit: Some(start + limit),
        ..ItemQuery::default()
    };
    // Media types narrow the kinds, as on /Items.
    for m in q.list("MediaTypes") {
        if m.eq_ignore_ascii_case("video") {
            query.include_kinds.extend([
                ItemKind::Movie,
                ItemKind::Episode,
                ItemKind::Video,
                ItemKind::Trailer,
            ]);
        } else if m.eq_ignore_ascii_case("audio") {
            query.include_kinds.push(ItemKind::Audio);
        }
    }
    // Live TV's flags: kids, news and sports are tags, movies are movies;
    // nothing here is a Live TV series.
    for (flag, tag) in [
        (q.bool("IsKids"), "Kids"),
        (q.bool("IsNews"), "News"),
        (q.bool("IsSports"), "Sports"),
    ] {
        match flag {
            Some(true) => query.tags.push(tag.to_owned()),
            Some(false) => query.exclude_tags.push(tag.to_owned()),
            None => {}
        }
    }
    query.is_movie = q.bool("IsMovie");
    query.none = q.bool("IsSeries") == Some(true);
    let media = q.bool("IncludeMedia").unwrap_or(true);
    let artists = q.bool("IncludeArtists").unwrap_or(true);
    if !artists {
        query.exclude_kinds.push(ItemKind::MusicArtist);
    }
    if !media {
        // Only the by-name kinds: artists, if wanted.
        query.include_kinds = vec![ItemKind::MusicArtist];
        if !artists {
            query.none = true;
        }
    }
    if query.include_kinds.is_empty() && !include.is_empty() {
        // Only name kinds were asked for.
        query.limit = Some(0);
    }
    if query.include_kinds.is_empty() && query.exclude_kinds.is_empty() {
        // Folders and seasons make noisy hints.
        query.exclude_kinds = vec![
            ItemKind::Season,
            ItemKind::Folder,
            ItemKind::CollectionFolder,
        ];
    }
    let (items, total) = s.db.query_items(&query).await?;
    let dtos = item_dtos(&s, v.user, &items, &DtoOptions::default()).await?;
    let mut hints: Vec<Value> = items
        .iter()
        .zip(dtos)
        .map(|(i, d)| {
            json!({
                "ItemId": i.id,
                "Id": i.id,
                "Name": i.name,
                "Type": d["Type"],
                "MediaType": d["MediaType"],
                "ProductionYear": i.production_year,
                "RunTimeTicks": i.run_time_ticks,
                "IsFolder": d["IsFolder"],
                "PrimaryImageTag": d["ImageTags"]["Primary"],
                "ThumbImageTag": d["ImageTags"]["Thumb"],
                "BackdropImageTag": d["BackdropImageTags"][0],
                "Series": d["SeriesName"],
                "SeriesId": d["SeriesId"],
                "IndexNumber": i.index_number,
                "ParentIndexNumber": i.parent_index_number,
                "ChannelId": null,
            })
        })
        .collect();
    let mut total = total;
    if want(ItemKind::Person) && q.bool("IncludePeople") != Some(false) {
        let (people, n) =
            s.db.names(
                ItemKind::Person,
                &NameQuery {
                    search: Some(term.to_owned()),
                    library_ids: v.libraries.clone(),
                    limit: Some(limit),
                    ..NameQuery::default()
                },
            )
            .await?;
        total += n;
        hints.extend(people.iter().map(|p| {
            let id = name_id(ItemKind::Person, p);
            json!({ "ItemId": id, "Id": id, "Name": p, "Type": "Person", "IsFolder": false })
        }));
    }
    for (kind, wanted) in [
        (ItemKind::Genre, q.bool("IncludeGenres").unwrap_or(true)),
        (ItemKind::Studio, q.bool("IncludeStudios").unwrap_or(true)),
    ] {
        if !wanted || !want(kind) {
            continue;
        }
        let (found, n) =
            s.db.names(
                kind,
                &NameQuery {
                    search: Some(term.to_owned()),
                    library_ids: v.libraries.clone(),
                    limit: Some(limit),
                    ..NameQuery::default()
                },
            )
            .await?;
        total += n;
        hints.extend(found.iter().map(|g| {
            let id = name_id(kind, g);
            json!({ "ItemId": id, "Id": id, "Name": g, "Type": kind.as_str(), "IsFolder": true })
        }));
    }
    let hints: Vec<Value> = hints
        .into_iter()
        .skip(start as usize)
        .take(limit as usize)
        .collect();
    Ok(Json(
        json!({ "SearchHints": hints, "TotalRecordCount": total }),
    ))
}
