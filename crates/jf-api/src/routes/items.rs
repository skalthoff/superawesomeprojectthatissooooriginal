//! Browsing: items, views, latest, resume, next up, seasons and episodes.

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{Item, ItemQuery, ItemSort};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::{DtoOptions, item_dtos};
use crate::query::Q;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/items", get(items))
        .route("/users/{uid}/items", get(user_items))
        .route("/items/{id}", get(item))
        .route("/users/{uid}/items/{id}", get(user_item))
        .route("/userviews", get(views))
        .route("/users/{uid}/views", get(user_views))
        .route("/library/mediafolders", get(media_folders))
        .route("/items/latest", get(latest))
        .route("/users/{uid}/items/latest", get(user_latest))
        .route("/useritems/resume", get(resume))
        .route("/users/{uid}/items/resume", get(user_resume))
        .route("/shows/nextup", get(next_up))
        .route("/shows/{id}/seasons", get(seasons))
        .route("/shows/{id}/episodes", get(episodes))
        .route("/items/{id}/specialfeatures", get(special_features))
        .route(
            "/users/{uid}/items/{id}/specialfeatures",
            get(user_special_features),
        )
        .route("/items/{id}/localtrailers", get(local_trailers))
        .route(
            "/users/{uid}/items/{id}/localtrailers",
            get(user_local_trailers),
        )
        .route("/items/{id}/ancestors", get(ancestors))
        .route("/items/{id}/intros", get(empty_result))
        .route("/users/{uid}/items/{id}/intros", get(empty_result))
        .route("/items/{id}/thememedia", get(theme_media))
        .route("/items/{id}/themesongs", get(theme_list))
        .route("/items/{id}/themevideos", get(theme_list))
        .route("/shows/upcoming", get(empty_result))
        .route("/items/filters", get(filters))
        .route("/items/filters2", get(filters2))
        .route("/genres", get(genres))
        .route("/items/counts", get(counts))
}

/// Who a request is for and which libraries they may see.
pub struct Viewer {
    pub user: Option<JfId>,
    pub libraries: Option<Vec<JfId>>,
    pub is_admin: bool,
}

/// Resolve the user a request acts for: the one named in the path or
/// `userId`, which must be the caller unless the caller is an admin.
pub fn viewer(auth: &Authed, named: Option<JfId>) -> ApiResult<Viewer> {
    let me = auth.user_id();
    let user = match (named, me) {
        (Some(n), Some(m)) if n != m && !auth.is_admin() => return Err(ApiError::Forbidden),
        (Some(n), _) => Some(n),
        (None, m) => m,
    };
    let libraries = auth.user.as_ref().and_then(|(u, _)| {
        let all = u
            .policy
            .get("EnableAllFolders")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        (!all).then(|| {
            u.policy
                .get("EnabledFolders")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str()?.parse().ok())
                .collect()
        })
    });
    Ok(Viewer {
        user,
        libraries,
        is_admin: auth.is_admin(),
    })
}

fn result(items: Vec<Value>, total: u64, start: u32) -> Json<Value> {
    Json(json!({
        "Items": items,
        "TotalRecordCount": total,
        "StartIndex": start,
    }))
}

async fn empty_result() -> Json<Value> {
    result(Vec::new(), 0, 0)
}

fn kinds(q: &Q, name: &str) -> Vec<ItemKind> {
    q.list(name).iter().filter_map(|k| k.parse().ok()).collect()
}

fn sort(q: &Q) -> Vec<(ItemSort, bool)> {
    let orders: Vec<bool> = q
        .list("SortOrder")
        .iter()
        .map(|o| o.eq_ignore_ascii_case("descending"))
        .collect();
    q.list("SortBy")
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let key = match s.to_ascii_lowercase().as_str() {
                // Jellyfin Web sorts series by "SeriesSortName,SortName".
                "seriessortname" => ItemSort::SortName,
                "datelastcontentadded" => ItemSort::DateCreated,
                "officialrating" => return None,
                other => ItemSort::parse(other)?,
            };
            let desc = orders
                .get(i)
                .or_else(|| orders.first())
                .copied()
                .unwrap_or(false);
            Some((key, desc))
        })
        .collect()
}

/// Translate an `/Items` query.
fn item_query(q: &Q, v: &Viewer) -> ApiResult<ItemQuery> {
    let filters: Vec<String> = q
        .list("Filters")
        .iter()
        .map(|f| f.to_ascii_lowercase())
        .collect();
    let has = |f: &str| filters.iter().any(|x| x == f);
    let mut include = kinds(q, "IncludeItemTypes");
    if include.is_empty() {
        // Each media type stands for the item kinds that carry it; a list
        // is their union. Jellyfin Web builds an album's play queue with
        // `MediaTypes=Audio,Video`, which used to mean video only, so the
        // queue came back empty and nothing played.
        for m in q.list("MediaTypes") {
            let add: &[ItemKind] = if m.eq_ignore_ascii_case("video") {
                &[
                    ItemKind::Movie,
                    ItemKind::Episode,
                    ItemKind::Video,
                    ItemKind::Trailer,
                ]
            } else if m.eq_ignore_ascii_case("audio") {
                &[ItemKind::Audio]
            } else {
                &[]
            };
            for k in add {
                if !include.contains(k) {
                    include.push(*k);
                }
            }
        }
    }
    let is_played = if has("isplayed") {
        Some(true)
    } else if has("isunplayed") {
        Some(false)
    } else {
        q.bool("IsPlayed")
    };
    Ok(ItemQuery {
        parent_id: q.id("ParentId")?,
        recursive: q.bool("Recursive").unwrap_or(false),
        ids: q.ids("Ids"),
        include_kinds: include,
        exclude_kinds: kinds(q, "ExcludeItemTypes"),
        is_folder: if has("isfolder") {
            Some(true)
        } else if has("isnotfolder") {
            Some(false)
        } else {
            q.bool("IsFolder")
        },
        series_id: q.id("SeriesId")?,
        season_id: None,
        parent_index_number: q.int("ParentIndexNumber"),
        search_term: q.str("SearchTerm").map(str::to_owned),
        name_starts_with: q.str("NameStartsWith").map(str::to_owned),
        name_less_than: q.str("NameLessThan").map(str::to_owned),
        name_starts_with_or_greater: q.str("NameStartsWithOrGreater").map(str::to_owned),
        years: q
            .list("Years")
            .iter()
            .filter_map(|y| y.parse().ok())
            .collect(),
        genres: q.list("Genres"),
        people: q.list("Person"),
        studios: q.list("Studios"),
        official_ratings: q.list("OfficialRatings"),
        min_date_created: None,
        library_ids: v.libraries.clone(),
        user_id: v.user,
        is_played,
        is_favorite: if has("isfavorite") || has("isfavoriteorlikes") {
            Some(true)
        } else {
            q.bool("IsFavorite")
        },
        is_resumable: has("isresumable"),
        include_hidden: false,
        exclude_virtual: q.bool("IsMissing") != Some(true),
        artist_ids: q.ids("ArtistIds"),
        album_artist_ids: q.ids("AlbumArtistIds"),
        contributing_artist_ids: q.ids("ContributingArtistIds"),
        album_ids: q.ids("AlbumIds"),
        linked: None,
        sort: sort(q),
        start_index: q.int("StartIndex").unwrap_or(0),
        limit: q.int("Limit"),
    })
}

async fn list(state: &AppState, v: &Viewer, q: &Q) -> ApiResult<Json<Value>> {
    let mut query = item_query(q, v)?;
    if !crate::routes::names::apply_id_filters(state, q, &mut query).await? {
        return Ok(result(Vec::new(), 0, query.start_index));
    }
    // Searching from the top level means the whole library.
    if query.search_term.is_some() && query.parent_id.is_none() {
        query.recursive = true;
    }
    // A top-level, non-recursive list is the user's libraries.
    if query.parent_id.is_none() && !query.recursive && query.ids.is_empty() {
        return views_result(state, v, q).await;
    }
    // A playlist's children are its entries, in order.
    if let Some(p) = query.parent_id
        && state
            .db
            .item(p)
            .await?
            .is_some_and(|i| i.kind == ItemKind::Playlist)
    {
        return crate::routes::playlists::playlist_items(state, v, p, q).await;
    }
    let (items, total) = state.db.query_items(&query).await?;
    let dtos = item_dtos(
        state,
        v.user,
        &items,
        &DtoOptions::from_query(q, v.is_admin),
    )
    .await?;
    Ok(result(dtos, total, query.start_index))
}

async fn items(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    crate::downloads::prequeue(&state, &auth, &v, &q);
    list(&state, &v, &q).await
}

async fn user_items(
    State(state): State<AppState>,
    auth: Authed,
    Path(uid): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    list(&state, &v, &q).await
}

/// Fetch an item the viewer may see.
pub async fn visible_item(state: &AppState, v: &Viewer, id: JfId) -> ApiResult<Item> {
    let item = state.db.item(id).await?.ok_or(ApiError::NotFound)?;
    if let Some(libs) = &v.libraries {
        let lib = if item.kind == ItemKind::CollectionFolder {
            Some(item.id)
        } else {
            item.library_id
        };
        if lib.is_some_and(|l| !libs.contains(&l)) {
            return Err(ApiError::NotFound);
        }
    }
    Ok(item)
}

async fn single(state: &AppState, v: &Viewer, id: JfId) -> ApiResult<Json<Value>> {
    let item = match visible_item(state, v, id).await {
        Err(ApiError::NotFound) => {
            // People, genres and studios are names, not stored items.
            return match crate::routes::names::lookup(state, id).await? {
                Some((kind, name)) => Ok(Json(
                    crate::routes::names::name_dto(state, kind, &name).await,
                )),
                None => Err(ApiError::NotFound),
            };
        }
        other => other?,
    };
    let mut dtos = item_dtos(
        state,
        v.user,
        std::slice::from_ref(&item),
        &DtoOptions::all(v.is_admin),
    )
    .await?;
    Ok(Json(dtos.pop().unwrap_or_default()))
}

async fn item(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    single(&state, &v, id).await
}

async fn user_item(
    State(state): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    single(&state, &v, id).await
}

/// The user's libraries as `CollectionFolder` items.
async fn view_items(state: &AppState, v: &Viewer, collections: bool) -> ApiResult<Vec<Item>> {
    let libs = state.db.libraries().await?;
    // A "boxsets" library (from Jellyfin) is only the collections' folder,
    // which shows as its own view below.
    let mut ids: Vec<JfId> = libs
        .iter()
        .filter(|l| l.collection_type.as_deref() != Some("boxsets"))
        .map(|l| l.id)
        .filter(|id| v.libraries.as_ref().is_none_or(|a| a.contains(id)))
        .collect();
    // Collections show as their own view once there are any.
    let folder = jf_db::collections_folder_id();
    if collections
        && v.libraries.as_ref().is_none_or(|a| a.contains(&folder))
        && state.db.has_collections().await?
    {
        ids.push(folder);
    }
    // So do playlists the user can see.
    if collections && let Some(u) = v.user {
        let (_, n) = state
            .db
            .query_items(&ItemQuery {
                include_kinds: vec![ItemKind::Playlist],
                user_id: Some(u),
                include_hidden: true,
                limit: Some(0),
                ..ItemQuery::default()
            })
            .await?;
        if n > 0 {
            ids.push(jf_db::playlists_folder_id());
        }
    }
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let (mut items, _) = state
        .db
        .query_items(&ItemQuery {
            ids: ids.clone(),
            include_hidden: true,
            ..ItemQuery::default()
        })
        .await?;
    items.sort_by_key(|i| ids.iter().position(|x| *x == i.id));
    Ok(items)
}

async fn views_result(state: &AppState, v: &Viewer, q: &Q) -> ApiResult<Json<Value>> {
    views_with(state, v, q, true).await
}

async fn views_with(
    state: &AppState,
    v: &Viewer,
    q: &Q,
    collections: bool,
) -> ApiResult<Json<Value>> {
    let items = view_items(state, v, collections).await?;
    let total = items.len() as u64;
    let mut opts = DtoOptions::from_query(q, v.is_admin);
    opts.fields.insert("childcount".into());
    let dtos = item_dtos(state, v.user, &items, &opts).await?;
    Ok(result(dtos, total, 0))
}

async fn views(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    views_result(&state, &v, &q).await
}

async fn user_views(
    State(state): State<AppState>,
    auth: Authed,
    Path(uid): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    views_result(&state, &v, &q).await
}

async fn media_folders(
    State(state): State<AppState>,
    auth: Authed,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, None)?;
    // Only real libraries here; this feeds library management screens.
    views_with(&state, &v, &q, false).await
}

/// Recently added: newest first, episodes grouped under their series.
async fn latest_items(state: &AppState, v: &Viewer, q: &Q) -> ApiResult<Json<Value>> {
    let limit: usize = q.int("Limit").unwrap_or(20);
    let parent = q.id("ParentId")?;
    let group = q.bool("GroupItems").unwrap_or(true);
    let hide_played = v.user.is_some();
    let mut include = kinds(q, "IncludeItemTypes");
    if include.is_empty() {
        let music = match parent {
            Some(p) => state
                .db
                .libraries()
                .await?
                .iter()
                .any(|l| l.id == p && l.collection_type.as_deref() == Some("music")),
            None => false,
        };
        include = if music {
            vec![ItemKind::Audio]
        } else {
            vec![ItemKind::Movie, ItemKind::Episode, ItemKind::Video]
        };
    }
    let mut out: Vec<Item> = Vec::new();
    // New tracks show as their albums.
    let mut seen_albums: std::collections::HashMap<JfId, usize> = std::collections::HashMap::new();
    let mut seen_series: std::collections::HashMap<JfId, usize> = std::collections::HashMap::new();
    let mut episodes_per_series: std::collections::HashMap<JfId, Vec<Item>> =
        std::collections::HashMap::new();
    let page = 200;
    let mut start = 0;
    // Walk newest items until enough distinct entries are found.
    loop {
        let (batch, total) = state
            .db
            .query_items(&ItemQuery {
                parent_id: parent,
                recursive: true,
                include_kinds: include.clone(),
                library_ids: v.libraries.clone(),
                user_id: v.user,
                is_played: hide_played.then_some(false),
                exclude_virtual: true,
                sort: vec![(ItemSort::DateCreated, true)],
                start_index: start,
                limit: Some(page),
                ..ItemQuery::default()
            })
            .await?;
        let n = batch.len();
        for item in batch {
            if out.len() >= limit {
                break;
            }
            match (group, item.kind, item.series_id) {
                (true, ItemKind::Episode, Some(sid)) => {
                    if let std::collections::hash_map::Entry::Vacant(e) = seen_series.entry(sid) {
                        e.insert(out.len());
                        out.push(item.clone());
                    }
                    episodes_per_series.entry(sid).or_default().push(item);
                }
                (true, ItemKind::Audio, _) if item.album_id.is_some() => {
                    if let Some(aid) = item.album_id
                        && let std::collections::hash_map::Entry::Vacant(e) = seen_albums.entry(aid)
                    {
                        e.insert(out.len());
                        out.push(item);
                    }
                }
                _ => out.push(item),
            }
        }
        start += page;
        if out.len() >= limit || n < page as usize || u64::from(start) >= total {
            break;
        }
    }
    // A series with several new episodes is shown as the series.
    let multi: Vec<JfId> = episodes_per_series
        .iter()
        .filter(|(_, eps)| eps.len() > 1)
        .map(|(s, _)| *s)
        .collect();
    if !multi.is_empty() {
        let (series, _) = state
            .db
            .query_items(&ItemQuery {
                ids: multi.clone(),
                ..ItemQuery::default()
            })
            .await?;
        for s in series {
            if let Some(&pos) = seen_series.get(&s.id) {
                out[pos] = s;
            }
        }
    }
    if !seen_albums.is_empty() {
        let (albums, _) = state
            .db
            .query_items(&ItemQuery {
                ids: seen_albums.keys().copied().collect(),
                ..ItemQuery::default()
            })
            .await?;
        for a in albums {
            if let Some(&pos) = seen_albums.get(&a.id) {
                out[pos] = a;
            }
        }
    }
    let opts = DtoOptions::from_query(q, v.is_admin);
    let mut dtos = item_dtos(state, v.user, &out, &opts).await?;
    for (d, item) in dtos.iter_mut().zip(&out) {
        if item.kind == ItemKind::Series
            && let Some(eps) = episodes_per_series.get(&item.id)
        {
            d["ChildCount"] = eps.len().into();
        }
    }
    Ok(Json(Value::Array(dtos)))
}

async fn latest(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    latest_items(&state, &v, &q).await
}

async fn user_latest(
    State(state): State<AppState>,
    auth: Authed,
    Path(uid): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    latest_items(&state, &v, &q).await
}

async fn resume_items(state: &AppState, v: &Viewer, q: &Q) -> ApiResult<Json<Value>> {
    if v.user.is_none() {
        return Ok(result(Vec::new(), 0, 0));
    }
    let mut include = kinds(q, "IncludeItemTypes");
    if include.is_empty() {
        let media = q.list("MediaTypes");
        let wants = |t: &str| media.is_empty() || media.iter().any(|m| m.eq_ignore_ascii_case(t));
        if wants("video") {
            include.extend([ItemKind::Movie, ItemKind::Episode, ItemKind::Video]);
        }
        if wants("audio") && !media.is_empty() {
            include.push(ItemKind::Audio);
        }
        // Books and photos: none here. An empty kind list would mean "all".
        if include.is_empty() {
            return Ok(result(Vec::new(), 0, 0));
        }
    }
    let query = ItemQuery {
        parent_id: q.id("ParentId")?,
        recursive: true,
        include_kinds: include,
        library_ids: v.libraries.clone(),
        user_id: v.user,
        // Played items being rewatched resume too, as upstream.
        is_resumable: true,
        search_term: q.str("SearchTerm").map(str::to_owned),
        sort: vec![(ItemSort::DatePlayed, true)],
        start_index: q.int("StartIndex").unwrap_or(0),
        limit: q.int("Limit"),
        ..ItemQuery::default()
    };
    let (items, total) = state.db.query_items(&query).await?;
    let dtos = item_dtos(
        state,
        v.user,
        &items,
        &DtoOptions::from_query(q, v.is_admin),
    )
    .await?;
    Ok(result(dtos, total, query.start_index))
}

async fn resume(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    resume_items(&state, &v, &q).await
}

async fn user_resume(
    State(state): State<AppState>,
    auth: Authed,
    Path(uid): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    resume_items(&state, &v, &q).await
}

async fn next_up(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let Some(user) = v.user else {
        return Ok(result(Vec::new(), 0, 0));
    };
    let limit: usize = q.int("Limit").unwrap_or(24);
    let start: usize = q.int("StartIndex").unwrap_or(0);
    let parent = q.id("ParentId")?;
    let cutoff = q
        .str("NextUpDateCutoff")
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&chrono::Utc));
    let asked = q.id("SeriesId")?;
    let enable_resumable = q.bool("EnableResumable").unwrap_or(true);
    let mut series: Vec<JfId> = match asked {
        Some(s) => vec![s],
        None => state
            .db
            .watched_series(user)
            .await?
            .into_iter()
            .filter(|(_, t)| cutoff.is_none_or(|c| *t >= c))
            .map(|(s, _)| s)
            .collect(),
    };
    // Drop series the user can't see or that sit outside the asked-for
    // parent before paging, so they don't use up the limit.
    let (visible, _) = state
        .db
        .query_items(&ItemQuery {
            ids: series.clone(),
            library_ids: v.libraries.clone(),
            ..ItemQuery::default()
        })
        .await?;
    let allowed: std::collections::HashSet<JfId> = visible
        .iter()
        .filter(|i| {
            parent.is_none_or(|p| i.id == p || i.library_id == Some(p) || i.parent_id == Some(p))
        })
        .map(|i| i.id)
        .collect();
    series.retain(|s| allowed.contains(s));
    let mut next = Vec::new();
    for s in series {
        let ep = match state.db.next_up_in_series(user, s).await? {
            Some(e) => Some(e),
            // Asking about one series that hasn't been started: begin at
            // the top. A finished series has nothing next.
            None if asked.is_some() => {
                let counts = state.db.episode_counts(user, &[s], false).await?;
                let untouched = counts.get(&s).is_none_or(|c| c.unplayed == c.total);
                if untouched {
                    state.db.first_episode(s).await?
                } else {
                    None
                }
            }
            None => None,
        };
        // The home screen asks without half-watched episodes: those are
        // in Continue Watching already.
        let ep = match ep {
            Some(e) if !enable_resumable => {
                let d = state.db.user_data(user, &[e]).await?;
                d.get(&e)
                    .is_none_or(|d| d.playback_position_ticks == 0)
                    .then_some(e)
            }
            other => other,
        };
        if let Some(e) = ep {
            next.push(e);
        }
        if next.len() >= start + limit {
            break;
        }
    }
    let ids: Vec<JfId> = next.into_iter().skip(start).take(limit).collect();
    if ids.is_empty() {
        return Ok(result(Vec::new(), 0, 0));
    }
    let (mut items, _) = state
        .db
        .query_items(&ItemQuery {
            ids: ids.clone(),
            library_ids: v.libraries.clone(),
            ..ItemQuery::default()
        })
        .await?;
    items.sort_by_key(|i| ids.iter().position(|x| *x == i.id));
    let dtos = item_dtos(
        &state,
        v.user,
        &items,
        &DtoOptions::from_query(&q, v.is_admin),
    )
    .await?;
    let total = dtos.len() as u64;
    Ok(result(dtos, total, u32::try_from(start).unwrap_or(0)))
}

async fn seasons(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    visible_item(&state, &v, id).await?;
    let (items, _) = state
        .db
        .query_items(&ItemQuery {
            series_id: Some(id),
            include_kinds: vec![ItemKind::Season],
            user_id: v.user,
            sort: vec![(ItemSort::IndexNumber, false), (ItemSort::SortName, false)],
            ..ItemQuery::default()
        })
        .await?;
    // Leave out folderless seasons that have no episodes (upstream hides
    // "missing" seasons the same way).
    let ids: Vec<JfId> = items.iter().map(|i| i.id).collect();
    let counts = state
        .db
        .episode_counts(v.user.unwrap_or_default(), &ids, true)
        .await?;
    let items: Vec<Item> = items
        .into_iter()
        .filter(|s| !s.is_virtual || counts.get(&s.id).is_some_and(|c| c.total > 0))
        // A season's played state is that of its episodes.
        .filter(|s| {
            q.bool("IsPlayed").is_none_or(|want| {
                let played = counts
                    .get(&s.id)
                    .is_some_and(|c| c.total > 0 && c.unplayed == 0);
                played == want
            })
        })
        .collect();
    let total = items.len() as u64;
    let dtos = item_dtos(
        &state,
        v.user,
        &items,
        &DtoOptions::from_query(&q, v.is_admin),
    )
    .await?;
    Ok(result(dtos, total, 0))
}

async fn episodes(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    visible_item(&state, &v, id).await?;
    let season_id = q.id("SeasonId")?;
    let mut query = ItemQuery {
        series_id: Some(id),
        include_kinds: vec![ItemKind::Episode],
        user_id: v.user,
        is_played: q.bool("IsPlayed"),
        exclude_virtual: true,
        sort: vec![
            (ItemSort::ParentIndexNumber, false),
            (ItemSort::IndexNumber, false),
            (ItemSort::SortName, false),
        ],
        ..ItemQuery::default()
    };
    if let Some(s) = season_id {
        query.season_id = Some(s);
    } else if let Some(n) = q.int("Season") {
        query.parent_index_number = Some(n);
    }
    let (mut items, _) = state.db.query_items(&query).await?;
    // Specials sort with season zero, as upstream does without air dates.
    if let Some(start) = q.id("StartItemId")?
        && let Some(pos) = items.iter().position(|i| i.id == start)
    {
        items.drain(..pos);
    }
    let start: usize = q.int("StartIndex").unwrap_or(0);
    let total = items.len() as u64;
    let items: Vec<Item> = items
        .into_iter()
        .skip(start)
        .take(q.int("Limit").unwrap_or(usize::MAX))
        .collect();
    let dtos = item_dtos(
        &state,
        v.user,
        &items,
        &DtoOptions::from_query(&q, v.is_admin),
    )
    .await?;
    Ok(result(dtos, total, u32::try_from(start).unwrap_or(0)))
}

async fn extras_of(
    state: &AppState,
    v: &Viewer,
    id: JfId,
    trailers: bool,
) -> ApiResult<Json<Value>> {
    visible_item(state, v, id).await?;
    let extras: Vec<Item> = state
        .db
        .extras(id)
        .await?
        .into_iter()
        .filter(|e| (e.extra_type.as_deref() == Some("Trailer")) == trailers)
        .collect();
    let mut opts = DtoOptions::all(v.is_admin);
    opts.all = false;
    opts.fields.insert("mediasources".into());
    let dtos = item_dtos(state, v.user, &extras, &opts).await?;
    Ok(Json(Value::Array(dtos)))
}

async fn special_features(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    extras_of(&state, &v, id, false).await
}

async fn user_special_features(
    State(state): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    extras_of(&state, &v, id, false).await
}

async fn local_trailers(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    extras_of(&state, &v, id, true).await
}

async fn user_local_trailers(
    State(state): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    extras_of(&state, &v, id, true).await
}

async fn ancestors(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let mut item = visible_item(&state, &v, id).await?;
    let mut chain = Vec::new();
    while let Some(p) = item.parent_id {
        let Some(parent) = state.db.item(p).await? else {
            break;
        };
        chain.push(parent.clone());
        item = parent;
        if chain.len() > 32 {
            break;
        }
    }
    let dtos = item_dtos(
        &state,
        v.user,
        &chain,
        &DtoOptions::from_query(&q, v.is_admin),
    )
    .await?;
    Ok(Json(Value::Array(dtos)))
}

async fn theme_media() -> Json<Value> {
    let empty =
        json!({"Items": [], "TotalRecordCount": 0, "StartIndex": 0, "OwnerId": JfId::default()});
    Json(json!({
        "ThemeVideosResult": empty,
        "ThemeSongsResult": empty,
        "SoundtrackSongsResult": empty,
    }))
}

/// `/Items/{id}/ThemeSongs` and `ThemeVideos`: none yet. Android TV and
/// Swiftfin ask on every details page.
async fn theme_list(Path(id): Path<JfId>) -> Json<Value> {
    Json(json!({"Items": [], "TotalRecordCount": 0, "StartIndex": 0, "OwnerId": id}))
}

async fn facets(
    state: &AppState,
    auth: &Authed,
    q: &Q,
) -> ApiResult<(Vec<String>, Vec<i32>, Vec<String>)> {
    let v = viewer(auth, q.id("UserId")?)?;
    Ok(state
        .db
        .item_filters(
            v.libraries.as_deref(),
            q.id("ParentId")?,
            &kinds(q, "IncludeItemTypes"),
        )
        .await?)
}

async fn filters(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let (genres, years, ratings) = facets(&state, &auth, &q).await?;
    Ok(Json(json!({
        "Genres": genres,
        "Tags": [],
        "OfficialRatings": ratings,
        "Years": years,
    })))
}

async fn filters2(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let (genres, _, _) = facets(&state, &auth, &q).await?;
    let genres: Vec<Value> = genres
        .iter()
        .map(|g| json!({"Name": g, "Id": crate::item_dto::name_id(ItemKind::Genre, g)}))
        .collect();
    Ok(Json(json!({"Genres": genres, "Tags": []})))
}

async fn genres(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    // Asked about music only (Lyrebird), across the libraries or one
    // library: music genres. Narrower parents keep the facets below.
    let include = kinds(&q, "IncludeItemTypes");
    let library_scope = match q.id("ParentId")? {
        None => true,
        Some(p) => state
            .db
            .item(p)
            .await?
            .is_some_and(|i| i.kind == ItemKind::CollectionFolder),
    };
    // Jellyfin Web's Genres tab in a music library asks with only the
    // library as parent; Jellyfin answers with music genres there, and
    // a plain genre led to an empty list of movies and shows.
    if let Some(p) = q.id("ParentId")?
        && state
            .db
            .libraries()
            .await?
            .iter()
            .any(|l| l.id == p && l.collection_type.as_deref() == Some("music"))
    {
        return crate::routes::music::music_genre_list(&state, &auth, &q).await;
    }
    if library_scope
        && !include.is_empty()
        && include.iter().all(|k| {
            matches!(
                k,
                ItemKind::Audio | ItemKind::MusicAlbum | ItemKind::MusicArtist
            )
        })
    {
        return crate::routes::music::music_genre_list(&state, &auth, &q).await;
    }
    let (genres, _, _) = facets(&state, &auth, &q).await?;
    let server_id = state.settings().await.server_id;
    let items: Vec<Value> = genres
        .iter()
        .map(|g| {
            json!({
                "Name": g,
                "ServerId": server_id,
                "Id": crate::item_dto::name_id(ItemKind::Genre, g),
                "Type": "Genre",
                "IsFolder": true,
                "ImageTags": {},
                "BackdropImageTags": [],
                "LocationType": "FileSystem",
                "MediaType": "Unknown",
            })
        })
        .collect();
    let total = items.len() as u64;
    Ok(result(items, total, 0))
}

async fn counts(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let count = |k: ItemKind| {
        let state = state.clone();
        let libs = v.libraries.clone();
        async move {
            state
                .db
                .query_items(&ItemQuery {
                    recursive: true,
                    include_kinds: vec![k],
                    library_ids: libs,
                    exclude_virtual: true,
                    limit: Some(0),
                    ..ItemQuery::default()
                })
                .await
                .map(|(_, n)| n)
        }
    };
    Ok(Json(json!({
        "MovieCount": count(ItemKind::Movie).await?,
        "SeriesCount": count(ItemKind::Series).await?,
        "EpisodeCount": count(ItemKind::Episode).await?,
        "ArtistCount": 0,
        "ProgramCount": 0,
        "TrailerCount": 0,
        "SongCount": count(ItemKind::Audio).await?,
        "AlbumCount": count(ItemKind::MusicAlbum).await?,
        "MusicVideoCount": 0,
        "BoxSetCount": count(ItemKind::BoxSet).await?,
        "BookCount": 0,
        "ItemCount": 0,
    })))
}
