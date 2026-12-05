//! Browsing: items, views, latest, resume, next up, seasons and episodes.

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{ExtraFilter, Item, ItemQuery, ItemSort};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::{DtoOptions, item_dtos};
use crate::query::Q;
use crate::routes::home_rows;
use crate::state::AppState;
use std::collections::HashMap;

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
        .route("/items/{id}/intros", get(intros))
        .route("/users/{uid}/items/{id}/intros", get(user_intros))
        .route("/items/{id}/criticreviews", get(intros))
        .route("/items/{id}/thememedia", get(theme_media))
        .route("/items/{id}/themesongs", get(theme_songs))
        .route("/items/{id}/themevideos", get(theme_videos))
        .route("/shows/upcoming", get(upcoming))
        .route("/items/filters", get(filters))
        .route("/items/filters2", get(filters2))
        .route("/genres", get(genres))
        .route("/items/counts", get(counts))
        .route("/trailers", get(trailers))
        .route("/items/{id}/collections", get(item_collections))
        .route("/years", get(years))
        .route("/years/{year}", get(year))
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
    let libraries = auth
        .user
        .as_ref()
        .and_then(|(u, _)| policy_libraries(&u.policy));
    Ok(Viewer {
        user,
        libraries,
        is_admin: auth.is_admin(),
    })
}

/// The libraries a user policy allows, `None` for all of them.
pub fn policy_libraries(policy: &Value) -> Option<Vec<JfId>> {
    let all = policy
        .get("EnableAllFolders")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    (!all).then(|| {
        policy
            .get("EnabledFolders")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str()?.parse().ok())
            .collect()
    })
}

/// The viewer's `UserConfiguration` (display and home screen settings).
pub async fn user_config(state: &AppState, v: &Viewer) -> ApiResult<Value> {
    Ok(match v.user {
        Some(u) => state
            .db
            .user_by_id(u)
            .await?
            .map(|u| u.configuration)
            .unwrap_or_default(),
        None => Value::Null,
    })
}

/// Ids in a `UserConfiguration` list such as `MyMediaExcludes`.
fn config_ids(config: &Value, key: &str) -> Vec<JfId> {
    config
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str()?.parse().ok())
        .collect()
}

fn result(items: Vec<Value>, total: u64, start: u32) -> Json<Value> {
    Json(json!({
        "Items": items,
        "TotalRecordCount": total,
        "StartIndex": start,
    }))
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
    let include_was_empty = include.is_empty();
    // Live TV's kids, news and sports flags are tags on library items.
    let flags = [
        (q.bool("IsKids"), "Kids"),
        (q.bool("IsNews"), "News"),
        (q.bool("IsSports"), "Sports"),
    ];
    let program_tags = |want: Option<bool>| {
        flags
            .iter()
            .filter(move |(f, _)| *f == want)
            .map(|(_, t)| (*t).to_owned())
    };
    // Only virtual items when only the Virtual location type is asked
    // for; every type but Virtual means none.
    let locations = q.list("LocationTypes");
    let only_virtual = !locations.is_empty()
        && locations.len() < 4
        && locations.iter().all(|l| l.eq_ignore_ascii_case("virtual"));
    let exclude_virtual_location = q
        .list("ExcludeLocationTypes")
        .iter()
        .any(|l| l.eq_ignore_ascii_case("virtual"))
        || (!locations.is_empty() && !locations.iter().any(|l| l.eq_ignore_ascii_case("virtual")));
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
        exclude_virtual: exclude_virtual_location
            || (q.bool("IsMissing") != Some(true) && !only_virtual),
        artist_ids: artist_filter(q),
        album_artist_ids: q.ids("AlbumArtistIds"),
        contributing_artist_ids: q.ids("ContributingArtistIds"),
        album_ids: q.ids("AlbumIds"),
        linked: None,
        sort: sort(q),
        start_index: q.int("StartIndex").unwrap_or(0),
        limit: q.int("Limit"),
        exclude_ids: q.ids("ExcludeItemIds"),
        person_types: q.list("PersonTypes"),
        exclude_artist_ids: q.ids("ExcludeArtistIds"),
        album_names: q.list("Albums"),
        min_community_rating: q.int("MinCommunityRating"),
        min_critic_rating: q.int("MinCriticRating"),
        min_premiere_date: q.str("MinPremiereDate").and_then(day),
        max_premiere_date: q.str("MaxPremiereDate").and_then(day),
        min_date_last_saved: q
            .str("MinDateLastSaved")
            .or_else(|| q.str("MinDateLastSavedForUser"))
            .and_then(instant),
        has_overview: q.bool("HasOverview"),
        has_official_rating: q.bool("HasOfficialRating"),
        has_provider_ids: [
            ("Imdb", q.bool("HasImdbId")),
            ("Tmdb", q.bool("HasTmdbId")),
            ("Tvdb", q.bool("HasTvdbId")),
        ]
        .into_iter()
        .filter_map(|(p, v)| Some((p.to_owned(), v?)))
        .collect(),
        has_extras: [
            (ExtraFilter::Trailer, q.bool("HasTrailer")),
            (ExtraFilter::ThemeSong, q.bool("HasThemeSong")),
            (ExtraFilter::ThemeVideo, q.bool("HasThemeVideo")),
            (ExtraFilter::SpecialFeature, q.bool("HasSpecialFeature")),
        ]
        .into_iter()
        .filter_map(|(e, v)| Some((e, v?)))
        .collect(),
        has_subtitles: q.bool("HasSubtitles"),
        audio_languages: q.list("AudioLanguages"),
        subtitle_languages: q.list("SubtitleLanguages"),
        image_types: q.list("ImageTypes"),
        video_types: q.list("VideoTypes"),
        is_hd: q.bool("IsHd"),
        is_4k: q.bool("Is4K"),
        min_width: q.int("MinWidth"),
        min_height: q.int("MinHeight"),
        max_width: q.int("MaxWidth"),
        max_height: q.int("MaxHeight"),
        is_3d: q.bool("Is3D"),
        is_locked: q.bool("IsLocked"),
        only_virtual,
        is_unaired: q.bool("IsUnaired"),
        series_statuses: q.list("SeriesStatus"),
        tags: program_tags(Some(true)).chain(q.list("Tags")).collect(),
        exclude_tags: program_tags(Some(false))
            .chain(q.list("ExcludeTags"))
            .collect(),
        is_movie: q.bool("IsMovie").filter(|m| {
            // Asking for movies among movie types is no filter at all.
            !(*m && (include_was_empty
                || q.list("IncludeItemTypes")
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case("movie") || k.eq_ignore_ascii_case("trailer"))))
        }),
        // Library items are never Live TV series recordings or
        // placeholders, so asking only for those finds nothing.
        none: q.bool("IsSeries") == Some(true) || q.bool("IsPlaceHolder") == Some(true),
        is_liked: if has("likes") {
            Some(true)
        } else if has("dislikes") {
            Some(false)
        } else {
            None
        },
        is_favorite_or_liked: has("isfavoriteorlikes"),
        ..ItemQuery::default()
    })
}

fn day(s: &str) -> Option<chrono::NaiveDate> {
    s.get(..10)?.parse().ok()
}

fn instant(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|t| t.with_timezone(&chrono::Utc))
        .ok()
        .or_else(|| Some(day(s)?.and_hms_opt(0, 0, 0)?.and_utc()))
}

/// `MinOfficialRating`, `MaxOfficialRating` and `HasParentalRating`:
/// ratings are scored as upstream does, then turned into lists of the
/// rating strings this library actually holds.
async fn apply_rating_filters(state: &AppState, q: &Q, query: &mut ItemQuery) -> ApiResult<()> {
    use jf_core::ratings::{rating_score, within};
    let min = q.str("MinOfficialRating").and_then(rating_score);
    let max = q.str("MaxOfficialRating").and_then(rating_score);
    let has = q.bool("HasParentalRating");
    if min.is_none() && max.is_none() && has.is_none() {
        return Ok(());
    }
    let present = state.db.official_ratings().await?;
    if min.is_some() || max.is_some() {
        query.rating_not_in = present
            .iter()
            .filter(|r| !within(r, min, max))
            .cloned()
            .collect();
    }
    if has.is_some() || (min.is_none() && max.is_none()) {
        let scored: Vec<String> = present
            .iter()
            .filter(|r| rating_score(r).is_some())
            .cloned()
            .collect();
        match has {
            Some(true) => query.rating_in = Some(scored),
            Some(false) => query.rating_not_in.extend(scored),
            None => {}
        }
    }
    Ok(())
}

/// Whether movies and series in collections should show as their
/// collections, as upstream's `CollapseBoxSetItems`: asked for, or the
/// server groups them and the query has no filters that would hide the
/// collection.
async fn collapse_box_sets(
    state: &AppState,
    q: &Q,
    query: &ItemQuery,
    parent: Option<&Item>,
) -> ApiResult<bool> {
    if parent.is_some_and(|p| {
        matches!(
            p.kind,
            ItemKind::BoxSet | ItemKind::Season | ItemKind::MusicAlbum | ItemKind::MusicArtist
        )
    }) || !query.ids.is_empty()
        || query.search_term.is_some()
    {
        return Ok(false);
    }
    let filtered = query.is_favorite.is_some()
        || query.is_favorite_or_liked
        || query.is_liked.is_some()
        || query.is_played.is_some()
        || query.is_resumable
        || query.is_folder.is_some()
        || !query.genres.is_empty()
        || !query.people.is_empty()
        || !query.studios.is_empty()
        || !query.has_provider_ids.is_empty()
        || !query.has_extras.is_empty()
        || query.has_overview.is_some()
        || query.has_official_rating.is_some()
        || query.has_subtitles.is_some()
        || !query.image_types.is_empty()
        || query.is_3d.is_some()
        || query.is_hd.is_some()
        || query.is_4k.is_some()
        || query.is_locked.is_some()
        || !query.years.is_empty()
        || !query.official_ratings.is_empty()
        || !query.tags.is_empty()
        || query.min_community_rating.is_some()
        || query.min_critic_rating.is_some()
        || query.rating_in.is_some()
        || !query.rating_not_in.is_empty();
    if filtered {
        return Ok(false);
    }
    if let Some(asked) = q.bool("CollapseBoxSetItems") {
        return Ok(asked);
    }
    let has = |k: ItemKind| query.include_kinds.is_empty() || query.include_kinds.contains(&k);
    let config = state
        .db
        .config_document("server")
        .await?
        .unwrap_or_default();
    let flag = |k: &str| config.get(k).and_then(Value::as_bool).unwrap_or(false);
    Ok(
        (has(ItemKind::Movie) && flag("EnableGroupingMoviesIntoCollections"))
            || (has(ItemKind::Series) && flag("EnableGroupingShowsIntoCollections")),
    )
}

async fn list(state: &AppState, v: &Viewer, q: &Q) -> ApiResult<Json<Value>> {
    let mut query = item_query(q, v)?;
    if !crate::routes::names::apply_id_filters(state, q, &mut query).await? {
        return Ok(result(Vec::new(), 0, query.start_index));
    }
    apply_rating_filters(state, q, &mut query).await?;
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
    let parent = match query.parent_id {
        Some(p) => state.db.item(p).await?,
        None => None,
    };
    query.collapse_box_sets = collapse_box_sets(state, q, &query, parent.as_ref()).await?;
    let (items, total) = match q.id("AdjacentTo")? {
        Some(target) => adjacent(state, query.clone(), target).await?,
        None => state.db.query_items(&query).await?,
    };
    let dtos = item_dtos(
        state,
        v.user,
        &items,
        &DtoOptions::from_query(q, v.is_admin),
    )
    .await?;
    Ok(result(dtos, total, query.start_index))
}

/// `ArtistIds`, or `Artists` by name, which replaces them as upstream's
/// `ItemsController` does. Names resolve to the by-name artist's id, as
/// `LibraryManager.GetArtist`; an empty result means no artist filter.
fn artist_filter(q: &Q) -> Vec<JfId> {
    let names = q.pipe_list("Artists");
    if names.is_empty() {
        q.ids("ArtistIds")
    } else {
        names
            .iter()
            .map(|n| jf_db::name_id(ItemKind::MusicArtist, n))
            .collect()
    }
}

/// `AdjacentTo`: the item and its neighbours in the listing, as upstream's
/// `FilterForAdjacency` (previous, the item, next).
async fn adjacent(
    state: &AppState,
    mut query: ItemQuery,
    target: JfId,
) -> ApiResult<(Vec<Item>, u64)> {
    // Without a parent, the target's siblings.
    if query.parent_id.is_none()
        && let Some(t) = state.db.item(target).await?
    {
        query.parent_id = t.parent_id;
    }
    query.start_index = 0;
    query.limit = None;
    let (all, _) = state.db.query_items(&query).await?;
    let out = neighbours(all, target);
    let n = out.len() as u64;
    Ok((out, n))
}

/// The item with `target`'s id and the ones either side of it.
pub(crate) fn neighbours(all: Vec<Item>, target: JfId) -> Vec<Item> {
    let Some(pos) = all.iter().position(|i| i.id == target) else {
        return Vec::new();
    };
    let from = pos.saturating_sub(1);
    all.into_iter().skip(from).take(pos + 2 - from).collect()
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
    let mut items = view_items(state, v, collections).await?;
    // The home screen's views follow the user's settings; library
    // management (MediaFolders) lists every library.
    if collections {
        let config = user_config(state, v).await?;
        // Libraries the user hid from My Media, unless asked for.
        if q.bool("IncludeHidden") != Some(true) {
            let hidden = config_ids(&config, "MyMediaExcludes");
            items.retain(|i| !hidden.contains(&i.id));
        }
        // The order the user set, the rest after in their usual order.
        let order = config_ids(&config, "OrderedViews");
        items.sort_by_key(|i| order.iter().position(|o| *o == i.id).unwrap_or(usize::MAX));
    }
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
    // Libraries are never hidden folders, so asking only for hidden ones
    // finds none.
    if q.bool("IsHidden") == Some(true) {
        return Ok(result(Vec::new(), 0, 0));
    }
    // Only real libraries here; this feeds library management screens.
    views_with(&state, &v, &q, false).await
}

/// Recently added: newest first, episodes grouped under their series.
async fn latest_items(state: &AppState, v: &Viewer, q: &Q) -> ApiResult<Json<Value>> {
    let limit: usize = q.int("Limit").unwrap_or(20);
    let parent = q.id("ParentId")?;
    let group = q.bool("GroupItems").unwrap_or(true);
    let config = user_config(state, v).await?;
    let music = match parent {
        Some(p) => state
            .db
            .libraries()
            .await?
            .iter()
            .any(|l| l.id == p && l.collection_type.as_deref() == Some("music")),
        None => false,
    };
    // Played items stay out unless asked for, or the user turned
    // HidePlayedInLatest off. Music ignores played state, as upstream.
    let is_played = if music || v.user.is_none() {
        None
    } else {
        q.bool("IsPlayed").or_else(|| {
            config
                .get("HidePlayedInLatest")
                .and_then(Value::as_bool)
                .unwrap_or(true)
                .then_some(false)
        })
    };
    // Without a parent: every library but those the user left out of
    // Latest.
    let mut library_ids = v.libraries.clone();
    let excluded = config_ids(&config, "LatestItemsExcludes");
    if parent.is_none() && !excluded.is_empty() {
        let all: Vec<JfId> = match &library_ids {
            Some(l) => l.clone(),
            None => state.db.libraries().await?.iter().map(|l| l.id).collect(),
        };
        library_ids = Some(all.into_iter().filter(|l| !excluded.contains(l)).collect());
    }
    let mut include = kinds(q, "IncludeItemTypes");
    if include.is_empty() {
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
                library_ids: library_ids.clone(),
                user_id: v.user,
                is_played,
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
    // What the user is playing right now isn't something to resume.
    let mut exclude_ids = q.ids("ExcludeItemIds");
    if q.bool("ExcludeActiveSessions") == Some(true)
        && let Some(u) = v.user
    {
        exclude_ids.extend(state.sessions.playing_items(u).await);
    }
    let query = ItemQuery {
        parent_id: q.id("ParentId")?,
        recursive: true,
        include_kinds: include,
        exclude_kinds: kinds(q, "ExcludeItemTypes"),
        exclude_ids,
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
    let video_only = query
        .include_kinds
        .iter()
        .all(|k| matches!(k, ItemKind::Movie | ItemKind::Episode | ItemKind::Video));
    let (items, total) = match v.user {
        // The home screen's row: rank every resume point (see home_rows).
        Some(user)
            if video_only && query.search_term.is_none() && home_rows::enabled(state).await =>
        {
            let all = ItemQuery {
                start_index: 0,
                limit: None,
                ..query.clone()
            };
            let (items, _) = state.db.query_items(&all).await?;
            let ranked = home_rows::Ctx::load(state, user)
                .await?
                .resume(state, &items)
                .await?;
            let order: Vec<JfId> = ranked.iter().filter(|r| r.shown).map(|r| r.id).collect();
            let total = order.len() as u64;
            let mut by_id: HashMap<JfId, Item> = items.into_iter().map(|i| (i.id, i)).collect();
            let page = order
                .iter()
                .skip(query.start_index as usize)
                .take(query.limit.map_or(usize::MAX, |l| l as usize))
                .filter_map(|id| by_id.remove(id))
                .collect();
            (page, total)
        }
        _ => state.db.query_items(&query).await?,
    };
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
    let rewatching = q.bool("EnableRewatching").unwrap_or(false);
    // The home screen's row: rank every started show (see home_rows).
    let ids: Vec<JfId> = if asked.is_none() && !rewatching && home_rows::enabled(&state).await {
        let next = next_up_candidates(&state, &v, user, parent, cutoff, enable_resumable).await?;
        let ctx = home_rows::Ctx::load(&state, user).await?;
        ctx.next_up(&state, &next)
            .await?
            .into_iter()
            .filter(|r| r.shown)
            .map(|r| r.id)
            .skip(start)
            .take(limit)
            .collect()
    } else {
        let series: Vec<JfId> = match asked {
            Some(s) => visible_series(&state, &v, parent, vec![(s, ())])
                .await?
                .into_iter()
                .map(|(s, ())| s)
                .collect(),
            None => visible_watched_series(&state, &v, user, parent, cutoff)
                .await?
                .into_iter()
                .map(|(s, _)| s)
                .collect(),
        };
        let mut next = Vec::new();
        for s in series {
            if let Some(e) =
                next_episode(&state, user, s, asked.is_some(), enable_resumable).await?
            {
                next.push(e);
            }
            // EnableRewatching: also the episode after the last one watched
            // again, in finished stretches of the show.
            if rewatching
                && let Some(e) = state.db.rewatch_next_in_series(user, s).await?
                && !next.contains(&e)
            {
                next.push(e);
            }
            if next.len() >= start + limit {
                break;
            }
        }
        next.into_iter().skip(start).take(limit).collect()
    };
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

/// Shows the user has watched episodes of, most recently watched first,
/// that they can see, under `parent` and watched since `cutoff`.
async fn visible_watched_series(
    state: &AppState,
    v: &Viewer,
    user: JfId,
    parent: Option<JfId>,
    cutoff: Option<chrono::DateTime<chrono::Utc>>,
) -> ApiResult<Vec<(JfId, chrono::DateTime<chrono::Utc>)>> {
    let series: Vec<(JfId, chrono::DateTime<chrono::Utc>)> = state
        .db
        .watched_series(user)
        .await?
        .into_iter()
        .filter(|(_, t)| cutoff.is_none_or(|c| *t >= c))
        .collect();
    visible_series(state, v, parent, series).await
}

/// `series` without the ones the user can't see or that sit outside
/// `parent`.
async fn visible_series<T>(
    state: &AppState,
    v: &Viewer,
    parent: Option<JfId>,
    mut series: Vec<(JfId, T)>,
) -> ApiResult<Vec<(JfId, T)>> {
    // An empty id list would mean "every item".
    if series.is_empty() {
        return Ok(series);
    }
    // Drop series the user can't see or that sit outside the asked-for
    // parent before paging, so they don't use up the limit.
    let (visible, _) = state
        .db
        .query_items(&ItemQuery {
            ids: series.iter().map(|s| s.0).collect(),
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
    series.retain(|s| allowed.contains(&s.0));
    Ok(series)
}

/// The episode Next Up offers for one show, if any.
async fn next_episode(
    state: &AppState,
    user: JfId,
    s: JfId,
    asked: bool,
    enable_resumable: bool,
) -> ApiResult<Option<JfId>> {
    let ep = match state.db.next_up_in_series(user, s).await? {
        Some(e) => Some(e),
        // Asking about one series that hasn't been started: begin at
        // the top. A finished series has nothing next.
        None if asked => {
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
    Ok(match ep {
        Some(e) if !enable_resumable => {
            let d = state.db.user_data(user, &[e]).await?;
            d.get(&e)
                .is_none_or(|d| d.playback_position_ticks == 0)
                .then_some(e)
        }
        other => other,
    })
}

/// Every started show's next episode: `(series, episode, show last
/// watched)`, for ranking.
pub(crate) async fn next_up_candidates(
    state: &AppState,
    v: &Viewer,
    user: JfId,
    parent: Option<JfId>,
    cutoff: Option<chrono::DateTime<chrono::Utc>>,
    enable_resumable: bool,
) -> ApiResult<Vec<(JfId, JfId, chrono::DateTime<chrono::Utc>)>> {
    let mut out = Vec::new();
    for (s, t) in visible_watched_series(state, v, user, parent, cutoff).await? {
        if let Some(e) = next_episode(state, user, s, false, enable_resumable).await? {
            out.push((s, e, t));
        }
    }
    Ok(out)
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
            is_special_season: q.bool("IsSpecialSeason"),
            sort: vec![(ItemSort::IndexNumber, false), (ItemSort::SortName, false)],
            ..ItemQuery::default()
        })
        .await?;
    // A season is missing when it has no folder and no episodes. Those
    // only show when asked for or the user displays missing episodes.
    let ids: Vec<JfId> = items.iter().map(|i| i.id).collect();
    let counts = state
        .db
        .episode_counts(v.user.unwrap_or_default(), &ids, true)
        .await?;
    let missing_wanted = match q.bool("IsMissing") {
        Some(m) => Some(m),
        None if display_missing(&state, &v).await? => None,
        None => Some(false),
    };
    let items: Vec<Item> = items
        .into_iter()
        .filter(|s| {
            let missing = s.is_virtual && counts.get(&s.id).is_none_or(|c| c.total == 0);
            missing_wanted.is_none_or(|m| m == missing)
        })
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
    let items = match q.id("AdjacentTo")? {
        Some(t) => neighbours(items, t),
        None => items,
    };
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

/// The user's DisplayMissingEpisodes setting.
async fn display_missing(state: &AppState, v: &Viewer) -> ApiResult<bool> {
    Ok(user_config(state, v)
        .await?
        .get("DisplayMissingEpisodes")
        .and_then(Value::as_bool)
        .unwrap_or(false))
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
        // Missing episodes when asked for, or when the user shows them.
        exclude_virtual: match q.bool("IsMissing") {
            Some(m) => !m,
            None => !display_missing(&state, &v).await?,
        },
        only_virtual: q.bool("IsMissing") == Some(true),
        sort: vec![
            (ItemSort::ParentIndexNumber, false),
            (ItemSort::IndexNumber, false),
            (ItemSort::SortName, false),
        ],
        ..ItemQuery::default()
    };
    // Upstream's only other episode order is a shuffle.
    if q.str("SortBy")
        .is_some_and(|s| s.eq_ignore_ascii_case("random"))
    {
        query.sort = vec![(ItemSort::Random, false)];
    }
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
    if let Some(t) = q.id("AdjacentTo")? {
        items = neighbours(items, t);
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
        .filter(|e| match e.extra_type.as_deref() {
            Some("Trailer") => trailers,
            // Theme media plays in the background; it isn't a special
            // feature (upstream's DisplayExtraTypes).
            Some("ThemeSong" | "ThemeVideo") => false,
            _ => !trailers,
        })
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

/// Theme songs or videos of an item, as a `ThemeMediaResult`. With
/// `InheritFromParent`, an episode or season without its own uses its
/// series' (and so on up), as upstream.
async fn theme_result(
    state: &AppState,
    v: &Viewer,
    q: &Q,
    id: JfId,
    extra_type: &str,
) -> ApiResult<Value> {
    let mut owner = visible_item(state, v, id).await?;
    let inherit = q.bool("InheritFromParent").unwrap_or(false);
    let mut found: Vec<Item>;
    loop {
        found = state
            .db
            .extras(owner.id)
            .await?
            .into_iter()
            .filter(|e| e.extra_type.as_deref() == Some(extra_type))
            .collect();
        let up = owner
            .series_id
            .filter(|s| *s != owner.id)
            .or(owner.parent_id);
        match up {
            Some(p) if found.is_empty() && inherit => match state.db.item(p).await? {
                Some(parent) if parent.kind != ItemKind::CollectionFolder => owner = parent,
                _ => break,
            },
            _ => break,
        }
    }
    let mut sorts = sort(q);
    if !sorts.is_empty() {
        // Sort through the database, which knows the play counts and dates.
        let ids: Vec<JfId> = found.iter().map(|i| i.id).collect();
        sorts.push((ItemSort::SortName, false));
        found = state
            .db
            .query_items(&ItemQuery {
                ids,
                include_hidden: true,
                user_id: v.user,
                sort: sorts,
                ..ItemQuery::default()
            })
            .await?
            .0;
    }
    let mut opts = DtoOptions::from_query(q, v.is_admin);
    opts.fields.insert("mediasources".into());
    let dtos = item_dtos(state, v.user, &found, &opts).await?;
    let n = dtos.len();
    let owner_id = if n == 0 { JfId::default() } else { owner.id };
    Ok(json!({"Items": dtos, "TotalRecordCount": n, "StartIndex": 0, "OwnerId": owner_id}))
}

async fn theme_media(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let songs = theme_result(&state, &v, &q, id, "ThemeSong").await?;
    let videos = theme_result(&state, &v, &q, id, "ThemeVideo").await?;
    Ok(Json(json!({
        "ThemeVideosResult": videos,
        "ThemeSongsResult": songs,
        "SoundtrackSongsResult": {"Items": [], "TotalRecordCount": 0, "StartIndex": 0, "OwnerId": JfId::default()},
    })))
}

async fn theme_songs(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    Ok(Json(theme_result(&state, &v, &q, id, "ThemeSong").await?))
}

async fn theme_videos(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    Ok(Json(theme_result(&state, &v, &q, id, "ThemeVideo").await?))
}

async fn facets(
    state: &AppState,
    auth: &Authed,
    q: &Q,
) -> ApiResult<(Vec<String>, Vec<i32>, Vec<String>, Vec<String>)> {
    let v = viewer(auth, q.id("UserId")?)?;
    let mut include = kinds(q, "IncludeItemTypes");
    for m in q.list("MediaTypes") {
        if m.eq_ignore_ascii_case("video") {
            include.extend([ItemKind::Movie, ItemKind::Episode, ItemKind::Video]);
        } else if m.eq_ignore_ascii_case("audio") {
            include.push(ItemKind::Audio);
        }
    }
    Ok(state
        .db
        .item_filters(v.libraries.as_deref(), q.id("ParentId")?, &include)
        .await?)
}

async fn filters(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let (genres, years, ratings, tags) = facets(&state, &auth, &q).await?;
    Ok(Json(json!({
        "Genres": genres,
        "Tags": tags,
        "OfficialRatings": ratings,
        "Years": years,
    })))
}

async fn filters2(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    // Live TV filters: library items are never airing programs, and Live
    // TV series flags don't apply to them, so asking for those finds none.
    if q.bool("IsAiring") == Some(true) || q.bool("IsSeries") == Some(true) {
        return Ok(Json(json!({"Genres": [], "Tags": []})));
    }
    // IsMovie narrows to movies, as on /Items.
    let q = if q.bool("IsMovie") == Some(true) {
        q.with("IncludeItemTypes", "Movie")
    } else {
        q
    };
    let (genres, _, _, tags) = facets(&state, &auth, &q).await?;
    let genres: Vec<Value> = genres
        .iter()
        .map(|g| json!({"Name": g, "Id": crate::item_dto::name_id(ItemKind::Genre, g)}))
        .collect();
    Ok(Json(json!({"Genres": genres, "Tags": tags})))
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
    let (genres, _, _, _) = facets(&state, &auth, &q).await?;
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
    let favourite = q.bool("IsFavorite");
    let count = |k: ItemKind| {
        let state = state.clone();
        let libs = v.libraries.clone();
        let user = v.user;
        async move {
            state
                .db
                .query_items(&ItemQuery {
                    recursive: true,
                    include_kinds: vec![k],
                    library_ids: libs,
                    user_id: user,
                    is_favorite: favourite,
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
        "ArtistCount": count(ItemKind::MusicArtist).await?,
        "ProgramCount": 0,
        "TrailerCount": count(ItemKind::Trailer).await?,
        "SongCount": count(ItemKind::Audio).await?,
        "AlbumCount": count(ItemKind::MusicAlbum).await?,
        "MusicVideoCount": 0,
        "BoxSetCount": count(ItemKind::BoxSet).await?,
        "BookCount": 0,
        "ItemCount": 0,
    })))
}

/// `/Trailers`: `/Items` for trailer items.
async fn trailers(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let q = q
        .with("IncludeItemTypes", "Trailer")
        .with("Recursive", "true");
    list(&state, &v, &q).await
}

fn year_dto(server_id: JfId, year: i32) -> Value {
    json!({
        "Name": year.to_string(),
        "ServerId": server_id,
        "Id": jf_db::year_id(year),
        "Type": "Year",
        "IsFolder": true,
        "ProductionYear": year,
        "ImageTags": {},
        "BackdropImageTags": [],
        "ImageBlurHashes": {},
        "LocationType": "FileSystem",
        "MediaType": "Unknown",
    })
}

/// `/Years`: the production years of the items in scope.
async fn years(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let mut include = kinds(&q, "IncludeItemTypes");
    for m in q.list("MediaTypes") {
        if m.eq_ignore_ascii_case("video") {
            include.extend([ItemKind::Movie, ItemKind::Episode, ItemKind::Video]);
        } else if m.eq_ignore_ascii_case("audio") {
            include.push(ItemKind::Audio);
        }
    }
    let query = ItemQuery {
        parent_id: q.id("ParentId")?,
        recursive: q.bool("Recursive").unwrap_or(true),
        include_kinds: include,
        exclude_kinds: kinds(&q, "ExcludeItemTypes"),
        library_ids: v.libraries.clone(),
        user_id: v.user,
        ..ItemQuery::default()
    };
    let mut years = state.db.production_years(&query).await?;
    let descending = q
        .list("SortOrder")
        .first()
        .is_some_and(|o| o.eq_ignore_ascii_case("descending"));
    if descending {
        years.reverse();
    }
    let total = years.len() as u64;
    let start: usize = q.int("StartIndex").unwrap_or(0);
    let server_id = state.settings().await.server_id;
    let dtos: Vec<Value> = years
        .into_iter()
        .skip(start)
        .take(q.int("Limit").unwrap_or(usize::MAX))
        .map(|y| year_dto(server_id, y))
        .collect();
    Ok(result(dtos, total, u32::try_from(start).unwrap_or(0)))
}

/// `/Years/{year}`.
async fn year(
    State(state): State<AppState>,
    auth: Authed,
    Path(year): Path<i32>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let _ = viewer(&auth, q.id("UserId")?)?;
    if year <= 0 {
        return Err(ApiError::NotFound);
    }
    Ok(Json(year_dto(state.settings().await.server_id, year)))
}

/// `/Shows/Upcoming`: episodes airing from yesterday on, soonest first.
async fn upcoming(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let query = ItemQuery {
        parent_id: q.id("ParentId")?,
        recursive: true,
        include_kinds: vec![ItemKind::Episode],
        library_ids: v.libraries.clone(),
        user_id: v.user,
        min_premiere_date: Some(chrono::Utc::now().date_naive() - chrono::Days::new(1)),
        sort: vec![(ItemSort::PremiereDate, false), (ItemSort::SortName, false)],
        start_index: q.int("StartIndex").unwrap_or(0),
        limit: q.int("Limit"),
        ..ItemQuery::default()
    };
    let (items, total) = state.db.query_items(&query).await?;
    let dtos = item_dtos(
        &state,
        v.user,
        &items,
        &DtoOptions::from_query(&q, v.is_admin),
    )
    .await?;
    Ok(result(dtos, total, query.start_index))
}

/// `/Items/{id}/Collections`: the collections an item is in.
async fn item_collections(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    visible_item(&state, &v, id).await?;
    let ids = state.db.collections_containing(id).await?;
    if ids.is_empty() {
        return Ok(result(Vec::new(), 0, 0));
    }
    let query = ItemQuery {
        ids,
        include_kinds: vec![ItemKind::BoxSet],
        user_id: v.user,
        start_index: q.int("StartIndex").unwrap_or(0),
        limit: q.int("Limit"),
        ..ItemQuery::default()
    };
    let (items, total) = state.db.query_items(&query).await?;
    let dtos = item_dtos(
        &state,
        v.user,
        &items,
        &DtoOptions::from_query(&q, v.is_admin),
    )
    .await?;
    Ok(result(dtos, total, query.start_index))
}

/// Intros come from intro-provider plugins, and critic reviews were
/// retired upstream; with neither, 12.4 answers an empty list for any
/// item the user can see. So do we.
async fn intros(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    visible_item(&state, &v, id).await?;
    Ok(result(Vec::new(), 0, 0))
}

async fn user_intros(
    State(state): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    visible_item(&state, &v, id).await?;
    Ok(result(Vec::new(), 0, 0))
}
