//! Recommendations: similar items, suggestions, the movie "Suggestions" rows
//! and instant mixes. The ranking lives in `jf-recommend`; this maps
//! Jellyfin's routes onto it and renders the results as `BaseItemDto`s.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::ItemQuery;
use jf_recommend::{MixSeed, Model, Scope};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::{DtoOptions, item_dtos, name_id};
use crate::query::Q;
use crate::routes::items::{Viewer, viewer, visible_item};
use crate::state::AppState;

/// Most items one call returns.
const MAX_LIMIT: usize = 1000;

pub fn router() -> Router<AppState> {
    let mut r = Router::new()
        .route("/items/suggestions", get(suggestions))
        .route("/movies/recommendations", get(movie_recommendations))
        .route("/artists/instantmix", get(query_mix))
        .route("/musicgenres/instantmix", get(query_mix))
        .route("/musicgenres/{name}/instantmix", get(genre_mix));
    for kind in ["items", "movies", "shows", "albums", "artists", "trailers"] {
        r = r.route(&format!("/{kind}/{{id}}/similar"), get(similar));
    }
    for kind in ["items", "songs", "albums", "artists", "playlists"] {
        r = r.route(&format!("/{kind}/{{id}}/instantmix"), get(item_mix));
    }
    r
}

async fn model(state: &AppState) -> ApiResult<Arc<Model>> {
    state
        .recommender
        .model()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))
}

fn limit(q: &Q, default: usize) -> usize {
    q.int::<usize>("Limit").unwrap_or(default).min(MAX_LIMIT)
}

fn scope(v: &Viewer) -> Scope<'_> {
    Scope {
        user: v.user,
        libraries: v.libraries.as_deref(),
    }
}

/// Load `ids` the viewer may see and render them, keeping the given order.
async fn render(state: &AppState, v: &Viewer, q: &Q, ids: &[JfId]) -> ApiResult<Vec<Value>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let (items, _) = state
        .db
        .query_items(&ItemQuery {
            ids: ids.to_vec(),
            library_ids: v.libraries.clone(),
            ..ItemQuery::default()
        })
        .await?;
    let mut by_id: HashMap<JfId, jf_db::Item> = items.into_iter().map(|i| (i.id, i)).collect();
    let ordered: Vec<jf_db::Item> = ids.iter().filter_map(|i| by_id.remove(i)).collect();
    item_dtos(
        state,
        v.user,
        &ordered,
        &DtoOptions::from_query(q, v.is_admin),
    )
    .await
}

fn result(items: Vec<Value>, start: usize) -> Json<Value> {
    let total = items.len() + start;
    paged(items, start, total)
}

fn paged(items: Vec<Value>, start: usize, total: usize) -> Json<Value> {
    Json(json!({
        "Items": items,
        "TotalRecordCount": total,
        "StartIndex": start,
    }))
}

/// `/Items/{id}/Similar` and the per-type variants.
async fn similar(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    visible_item(&state, &v, id).await?;
    let m = model(&state).await?;
    let mut ids = m.similar(id, &scope(&v), limit(&q, 12));
    let exclude = q.ids("ExcludeArtistIds");
    if !exclude.is_empty() {
        ids.retain(|i| !exclude.contains(i));
    }
    Ok(result(render(&state, &v, &q, &ids).await?, 0))
}

/// `/Items/Suggestions`: unwatched and unheard things that fit the user.
async fn suggestions(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    if v.user.is_none() {
        return Ok(result(Vec::new(), 0));
    }
    let mut kinds: Vec<ItemKind> = q
        .list("Type")
        .into_iter()
        .chain(q.list("IncludeItemTypes"))
        .filter_map(|k| k.parse().ok())
        .collect();
    if kinds.is_empty() {
        let media = q.list("MediaType");
        if media.iter().any(|m| m.eq_ignore_ascii_case("Audio")) {
            kinds.push(ItemKind::MusicAlbum);
        }
        if media.is_empty() || media.iter().any(|m| m.eq_ignore_ascii_case("Video")) {
            kinds.extend([ItemKind::Movie, ItemKind::Series]);
        }
    }
    let start = q.int::<usize>("StartIndex").unwrap_or(0).min(MAX_LIMIT);
    let n = limit(&q, 10);
    let m = model(&state).await?;
    let (ids, eligible) = m.suggestions_counted(&kinds, &scope(&v), start + n);
    let page: Vec<JfId> = ids.into_iter().skip(start).take(n).collect();
    let dtos = render(&state, &v, &q, &page).await?;
    Ok(paged(dtos, start, eligible.max(start)))
}

/// `/Movies/Recommendations`: the rows of the movie library's
/// "Suggestions" tab.
async fn movie_recommendations(
    State(state): State<AppState>,
    auth: Authed,
    q: Q,
) -> ApiResult<Json<Value>> {
    let mut v = viewer(&auth, q.id("UserId")?)?;
    if v.user.is_none() {
        return Ok(Json(json!([])));
    }
    if let Some(parent) = q.id("ParentId")? {
        let allowed = v.libraries.as_ref().is_none_or(|l| l.contains(&parent));
        v.libraries = Some(if allowed { vec![parent] } else { Vec::new() });
    }
    let categories = q.int::<usize>("CategoryLimit").unwrap_or(5).min(50);
    let per_row = q.int::<usize>("ItemLimit").unwrap_or(8).min(100);
    let m = model(&state).await?;
    let rows = m.movie_recommendations(&scope(&v), categories, per_row);

    let all: Vec<JfId> = rows.iter().flat_map(|r| r.items.iter().copied()).collect();
    let dtos = render(&state, &v, &q, &all).await?;
    let by_id: HashMap<String, Value> = dtos
        .into_iter()
        .filter_map(|d| Some((d.get("Id")?.as_str()?.to_owned(), d)))
        .collect();
    let out: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let items: Vec<Value> = r
                .items
                .iter()
                .filter_map(|i| by_id.get(&i.to_n()).cloned())
                .collect();
            let category = r
                .baseline_id
                .unwrap_or_else(|| name_id(ItemKind::Person, &r.baseline_name));
            json!({
                "Items": items,
                "RecommendationType": r.kind.as_str(),
                "BaselineItemName": r.baseline_name,
                "CategoryId": category.to_n(),
            })
        })
        .filter(|r| r["Items"].as_array().is_some_and(|a| !a.is_empty()))
        .collect();
    Ok(Json(Value::Array(out)))
}

/// Something new each time a mix is asked for.
fn nonce() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

/// What an id names: a library item the model knows, or a genre or artist
/// that exists only as a name (their ids are hashes of the name).
fn seed_for(m: &Model, id: JfId) -> Option<MixSeed> {
    if m.contains(id) {
        return Some(MixSeed::Item(id));
    }
    if let Some(g) = m
        .music_genres()
        .find(|g| name_id(ItemKind::MusicGenre, g) == id || name_id(ItemKind::Genre, g) == id)
    {
        return Some(MixSeed::Genre(g.to_owned()));
    }
    m.artist_names()
        .find(|a| name_id(ItemKind::MusicArtist, a) == id)
        .map(|a| MixSeed::Artist(a.to_owned()))
}

async fn mix(state: &AppState, v: &Viewer, q: &Q, seed: Option<MixSeed>) -> ApiResult<Json<Value>> {
    let Some(seed) = seed else {
        return Ok(result(Vec::new(), 0));
    };
    let m = model(state).await?;
    let ids = m.instant_mix(&seed, &scope(v), limit(q, 200), nonce());
    Ok(result(render(state, v, q, &ids).await?, 0))
}

/// The ids of an instant mix seeded by `id`, for a remote "instant mix"
/// play command.
pub(crate) async fn instant_mix_ids(
    state: &AppState,
    v: &Viewer,
    id: JfId,
) -> ApiResult<Vec<JfId>> {
    let m = model(state).await?;
    Ok(match seed_for(&m, id) {
        Some(seed) => m.instant_mix(&seed, &scope(v), 200, nonce()),
        None => Vec::new(),
    })
}

/// `/Songs/{id}/InstantMix`, `/Albums/…`, `/Artists/…`, `/Playlists/…`,
/// `/Items/…`.
async fn item_mix(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let m = model(&state).await?;
    let seed = seed_for(&m, id);
    if matches!(seed, Some(MixSeed::Item(_))) {
        visible_item(&state, &v, id).await?;
    }
    mix(&state, &v, &q, seed).await
}

/// `/Artists/InstantMix?id=` and `/MusicGenres/InstantMix?id=`.
async fn query_mix(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let id = q
        .id("Id")?
        .ok_or_else(|| ApiError::BadRequest("missing Id".into()))?;
    let m = model(&state).await?;
    let seed = seed_for(&m, id);
    if matches!(seed, Some(MixSeed::Item(_))) {
        visible_item(&state, &v, id).await?;
    }
    mix(&state, &v, &q, seed).await
}

/// `/MusicGenres/{name}/InstantMix`.
async fn genre_mix(
    State(state): State<AppState>,
    auth: Authed,
    Path(name): Path<String>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    mix(&state, &v, &q, Some(MixSeed::Genre(name))).await
}
