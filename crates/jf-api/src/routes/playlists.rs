//! Playlists: create, list, add, remove, reorder, share, delete, plus the
//! fork's shuffle, sort and batch move (skalthoff/jellyfin 4cb44d2).
//!
//! A playlist is an item (kind `Playlist`) in the "Playlists" folder. Its
//! entries have their own ids (`PlaylistItemId`): the item's id for its
//! first occurrence, as upstream does, and a random id for repeats.

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{Item, ItemQuery, NewPlaylist, NewPlaylistEntry, PlaylistInfo};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::{DtoOptions, item_dtos};
use crate::query::Q;
use crate::routes::items::{Viewer, viewer};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/playlists", post(create))
        .route("/playlists/{id}", get(info).post(update))
        .route("/playlists/{id}/items", get(items).post(add).delete(remove))
        .route("/playlists/{id}/items/move", post(move_many))
        .route("/playlists/{id}/items/{entry}/move/{index}", post(move_one))
        .route("/playlists/{id}/shuffle", post(shuffle))
        .route("/playlists/{id}/sort", post(sort))
        .route("/playlists/{id}/users", get(users))
        .route(
            "/playlists/{id}/users/{uid}",
            get(user_share).post(set_share).delete(delete_share),
        )
}

/// A JSON body field, whatever the case of its name.
fn field<'a>(body: &'a Value, name: &str) -> Option<&'a Value> {
    body.as_object()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

fn body_json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

fn ids_of(v: Option<&Value>) -> Vec<JfId> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|i| i.as_str()?.parse().ok())
        .collect()
}

fn shares_of(v: Option<&Value>) -> Option<Vec<(JfId, bool)>> {
    let a = v?.as_array()?;
    Some(
        a.iter()
            .filter_map(|s| {
                let u = field(s, "UserId")?.as_str()?.parse().ok()?;
                let e = field(s, "CanEdit")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Some((u, e))
            })
            .collect(),
    )
}

/// The playlist, if the caller may see it.
async fn visible(s: &AppState, v: &Viewer, id: JfId) -> ApiResult<(Item, PlaylistInfo)> {
    let info = s.db.playlist_info(id).await?.ok_or(ApiError::NotFound)?;
    let item = s.db.item(id).await?.ok_or(ApiError::NotFound)?;
    let ok = v.is_admin || v.user.is_some_and(|u| info.can_view(u));
    if !ok {
        return Err(ApiError::NotFound);
    }
    Ok((item, info))
}

/// The playlist, if the caller may change it.
async fn editable(s: &AppState, v: &Viewer, id: JfId) -> ApiResult<(Item, PlaylistInfo)> {
    let (item, info) = visible(s, v, id).await?;
    if !(v.is_admin || v.user.is_some_and(|u| info.can_edit(u))) {
        return Err(ApiError::Forbidden);
    }
    Ok((item, info))
}

/// The items with these ids. An empty list finds nothing (an empty id
/// filter in an item query would match everything).
async fn items_by_id(
    s: &AppState,
    ids: Vec<JfId>,
    library_ids: Option<Vec<JfId>>,
) -> ApiResult<HashMap<JfId, Item>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let (found, _) =
        s.db.query_items(&ItemQuery {
            ids,
            include_hidden: true,
            library_ids,
            ..ItemQuery::default()
        })
        .await?;
    Ok(found.into_iter().map(|i| (i.id, i)).collect())
}

/// Folders (an album, an artist, a series or season, a collection) stand
/// for their playable items in order, as in Jellyfin: "Add to playlist" on
/// an album adds its tracks, not the album.
async fn expand_folders(s: &AppState, items: &[JfId]) -> ApiResult<Vec<JfId>> {
    use jf_core::item::ItemKind;
    use jf_db::ItemSort;
    let found = items_by_id(s, items.to_vec(), None).await?;
    let mut out = Vec::new();
    for id in items {
        let Some(item) = found.get(id) else {
            out.push(*id);
            continue;
        };
        if !item.is_folder {
            out.push(*id);
            continue;
        }
        let mut q = ItemQuery {
            is_folder: Some(false),
            exclude_virtual: true,
            ..ItemQuery::default()
        };
        match item.kind {
            ItemKind::MusicAlbum => {
                q.album_ids = vec![*id];
                q.sort = vec![
                    (ItemSort::ParentIndexNumber, false),
                    (ItemSort::IndexNumber, false),
                    (ItemSort::SortName, false),
                ];
            }
            ItemKind::MusicArtist => {
                q.artist_ids = vec![*id];
                q.include_kinds = vec![ItemKind::Audio];
                q.sort = vec![
                    (ItemSort::Album, false),
                    (ItemSort::ParentIndexNumber, false),
                    (ItemSort::IndexNumber, false),
                ];
            }
            _ => {
                q.parent_id = Some(*id);
                q.recursive = true;
                q.sort = vec![
                    (ItemSort::ParentIndexNumber, false),
                    (ItemSort::IndexNumber, false),
                    (ItemSort::SortName, false),
                ];
            }
        }
        let (children, _) = s.db.query_items(&q).await?;
        out.extend(children.into_iter().map(|c| c.id));
    }
    Ok(out)
}

/// Entries for `items`: the item's own id unless it is already in the
/// playlist (or earlier in `items`), then a random one.
async fn new_entries(
    s: &AppState,
    playlist: JfId,
    items: &[JfId],
    allow_duplicates: bool,
) -> ApiResult<Vec<NewPlaylistEntry>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let expanded = expand_folders(s, items).await?;
    let items = expanded.as_slice();
    let existing = s.db.playlist_entries(playlist).await?;
    let mut used: std::collections::HashSet<JfId> = existing.iter().map(|(e, _)| *e).collect();
    let present: std::collections::HashSet<JfId> = existing.iter().map(|(_, i)| *i).collect();
    let paths: HashMap<JfId, Option<String>> = items_by_id(s, items.to_vec(), None)
        .await?
        .into_iter()
        .map(|(id, i)| (id, i.path))
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for id in items {
        let Some(path) = paths.get(id) else {
            continue;
        };
        if !allow_duplicates && (present.contains(id) || !seen.insert(*id)) {
            continue;
        }
        let entry_id = if used.insert(*id) {
            *id
        } else {
            let e = JfId::new_random();
            used.insert(e);
            e
        };
        out.push(NewPlaylistEntry {
            entry_id,
            item_id: *id,
            item_path: path.clone(),
        });
    }
    Ok(out)
}

/// `POST /Playlists`, with a JSON body or query parameters.
async fn create(
    State(s): State<AppState>,
    auth: Authed,
    q: Q,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let b = body_json(&body);
    let user = field(&b, "UserId")
        .and_then(Value::as_str)
        .and_then(|u| u.parse().ok())
        .or(q.id("UserId")?);
    let v = viewer(&auth, user)?;
    let owner = v.user.ok_or(ApiError::Forbidden)?;
    let name = field(&b, "Name")
        .and_then(Value::as_str)
        .or_else(|| q.str("Name"))
        .unwrap_or("New playlist")
        .to_owned();
    let mut ids = ids_of(field(&b, "Ids"));
    if ids.is_empty() {
        ids = q.ids("Ids");
    }
    let mut media_type = field(&b, "MediaType")
        .and_then(Value::as_str)
        .or_else(|| q.str("MediaType"))
        .map(str::to_owned);
    if media_type.is_none()
        && let Some(first) = ids.first()
        && let Some(item) = s.db.item(*first).await?
    {
        media_type = item.kind.media_type().map(str::to_owned);
    }
    let id = JfId::new_random();
    s.db.create_playlist_with_id(&NewPlaylist {
        id,
        name,
        owner_user_id: Some(owner),
        media_type,
        is_public: field(&b, "IsPublic")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        shares: shares_of(field(&b, "Users")).unwrap_or_default(),
        created_at: None,
    })
    .await?;
    let entries = new_entries(&s, id, &ids, true).await?;
    s.db.add_playlist_entries(id, &entries).await?;
    Ok(Json(json!({ "Id": id })))
}

/// `GET /Playlists/{id}`: sharing and items.
async fn info(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, None)?;
    let (_, info) = visible(&s, &v, id).await?;
    let entries = s.db.playlist_entries(id).await?;
    Ok(Json(json!({
        "OpenAccess": info.is_public,
        "Shares": shares_json(&info),
        "ItemIds": entries.iter().map(|(_, i)| *i).collect::<Vec<_>>(),
    })))
}

fn shares_json(info: &PlaylistInfo) -> Vec<Value> {
    info.shares
        .iter()
        .map(|(u, e)| json!({"UserId": u, "CanEdit": e}))
        .collect()
}

/// `POST /Playlists/{id}`: rename, replace items, share.
async fn update(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    body: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, None)?;
    let (_, info) = editable(&s, &v, id).await?;
    let b = body_json(&body);
    let shares = shares_of(field(&b, "Users"));
    let is_public = field(&b, "IsPublic").and_then(Value::as_bool);
    // Only the owner shares or publishes.
    let sharing = shares.is_some() || is_public.is_some_and(|p| p != info.is_public);
    if sharing && !(v.is_admin || v.user == info.owner_user_id) {
        return Err(ApiError::Forbidden);
    }
    s.db.update_playlist(
        id,
        field(&b, "Name").and_then(Value::as_str),
        is_public,
        shares.as_deref(),
    )
    .await?;
    if let Some(ids) = field(&b, "Ids").filter(|i| i.is_array()) {
        let old: Vec<JfId> =
            s.db.playlist_entries(id)
                .await?
                .into_iter()
                .map(|(e, _)| e)
                .collect();
        s.db.remove_playlist_entries(id, &old).await?;
        let entries = new_entries(&s, id, &ids_of(Some(ids)), true).await?;
        s.db.add_playlist_entries(id, &entries).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /Playlists/{id}/Items`: entries in order, with `PlaylistItemId`.
async fn items(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    playlist_items(&s, &v, id, &q).await
}

/// A playlist's entries in order, with `PlaylistItemId`. Also what
/// `/Items?ParentId={playlist}` answers (Lyrebird lists tracks that way).
pub(crate) async fn playlist_items(
    s: &AppState,
    v: &Viewer,
    id: JfId,
    q: &Q,
) -> ApiResult<Json<Value>> {
    let s = s.clone();
    visible(&s, v, id).await?;
    let entries = s.db.playlist_entries(id).await?;
    let ids: Vec<JfId> = entries.iter().map(|(_, i)| *i).collect();
    let by_id = items_by_id(&s, ids, v.libraries.clone()).await?;
    let kinds: Vec<ItemKind> = q
        .list("IncludeItemTypes")
        .iter()
        .filter_map(|k| k.parse().ok())
        .collect();
    let present: Vec<(JfId, &Item)> = entries
        .iter()
        .filter_map(|(e, i)| Some((*e, by_id.get(i)?)))
        .filter(|(_, i)| kinds.is_empty() || kinds.contains(&i.kind))
        .collect();
    let total = present.len();
    let start: usize = q.int("StartIndex").unwrap_or(0);
    let limit: usize = q.int("Limit").unwrap_or(usize::MAX);
    let page: Vec<(JfId, &Item)> = present.into_iter().skip(start).take(limit).collect();
    let page_items: Vec<Item> = page.iter().map(|(_, i)| (*i).clone()).collect();
    let mut dtos = item_dtos(
        &s,
        v.user,
        &page_items,
        &DtoOptions::from_query(q, v.is_admin),
    )
    .await?;
    for (d, (e, _)) in dtos.iter_mut().zip(&page) {
        d["PlaylistItemId"] = e.to_string().into();
    }
    Ok(Json(json!({
        "Items": dtos,
        "TotalRecordCount": total,
        "StartIndex": start,
    })))
}

/// `POST /Playlists/{id}/Items?ids=`: append; `allowDuplicates` is the
/// fork's.
async fn add(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, q.id("UserId")?)?;
    editable(&s, &v, id).await?;
    let entries = new_entries(
        &s,
        id,
        &q.ids("Ids"),
        q.bool("AllowDuplicates").unwrap_or(false),
    )
    .await?;
    s.db.add_playlist_entries(id, &entries).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /Playlists/{id}/Items?entryIds=`.
async fn remove(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, None)?;
    editable(&s, &v, id).await?;
    s.db.remove_playlist_entries(id, &q.ids("EntryIds")).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Move entries one by one, highest target first, as the fork does.
fn apply_moves(order: &mut Vec<JfId>, moves: &mut [(JfId, usize)]) {
    moves.sort_by_key(|(_, i)| std::cmp::Reverse(*i));
    for (entry, index) in moves.iter() {
        let Some(at) = order.iter().position(|e| e == entry) else {
            continue;
        };
        if at == *index {
            continue;
        }
        let e = order.remove(at);
        order.insert((*index).min(order.len()), e);
    }
}

async fn reorder(s: &AppState, id: JfId, mut moves: Vec<(JfId, usize)>) -> ApiResult<()> {
    let mut order: Vec<JfId> =
        s.db.playlist_entries(id)
            .await?
            .into_iter()
            .map(|(e, _)| e)
            .collect();
    apply_moves(&mut order, &mut moves);
    s.db.set_playlist_order(id, &order).await?;
    Ok(())
}

/// `POST /Playlists/{id}/Items/{entry}/Move/{index}`.
async fn move_one(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, entry, index)): Path<(JfId, JfId, usize)>,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, None)?;
    editable(&s, &v, id).await?;
    reorder(&s, id, vec![(entry, index)]).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /Playlists/{id}/Items/Move` with `{Items: [{PlaylistItemId,
/// NewIndex}]}` (the fork's).
async fn move_many(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    body: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, None)?;
    editable(&s, &v, id).await?;
    let b = body_json(&body);
    let moves: Vec<(JfId, usize)> = field(&b, "Items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let e = field(m, "PlaylistItemId")?.as_str()?.parse().ok()?;
            let i = usize::try_from(field(m, "NewIndex")?.as_i64()?.max(0)).ok()?;
            Some((e, i))
        })
        .collect();
    reorder(&s, id, moves).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /Playlists/{id}/Shuffle` (the fork's).
async fn shuffle(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, None)?;
    editable(&s, &v, id).await?;
    let mut order: Vec<(String, JfId)> =
        s.db.playlist_entries(id)
            .await?
            .into_iter()
            .map(|(e, _)| (JfId::new_random().to_n(), e))
            .collect();
    order.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let order: Vec<JfId> = order.into_iter().map(|(_, e)| e).collect();
    s.db.set_playlist_order(id, &order).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /Playlists/{id}/Sort` with `{SortBy, SortOrder}` (the fork's).
async fn sort(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    body: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, None)?;
    editable(&s, &v, id).await?;
    let b = body_json(&body);
    let by = field(&b, "SortBy")
        .and_then(Value::as_str)
        .unwrap_or("SortName")
        .to_ascii_lowercase();
    let desc = field(&b, "SortOrder")
        .and_then(Value::as_str)
        .is_some_and(|o| o.eq_ignore_ascii_case("descending"));
    let entries = s.db.playlist_entries(id).await?;
    let by_id = items_by_id(&s, entries.iter().map(|(_, i)| *i).collect(), None).await?;
    let first = |i: &Item, key: &str| -> String {
        i.metadata
            .get(key)
            .and_then(|a| a.get(0).or(Some(a)))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_lowercase()
    };
    #[derive(PartialEq, PartialOrd)]
    enum Key {
        Text(String),
        Num(i64),
    }
    let key = |i: Option<&Item>| -> Key {
        let Some(i) = i else {
            return Key::Text(String::new());
        };
        match by.as_str() {
            "album" => Key::Text(first(i, "Album")),
            "albumartist" => Key::Text(first(i, "AlbumArtists")),
            "artist" => Key::Text(first(i, "Artists")),
            "runtime" => Key::Num(i.run_time_ticks.unwrap_or(0)),
            "datecreated" => Key::Num(i.created_at.timestamp_micros()),
            _ => Key::Text(i.sort_name.clone()),
        }
    };
    let mut keyed: Vec<(Key, JfId)> = entries
        .iter()
        .map(|(e, i)| (key(by_id.get(i)), *e))
        .collect();
    if by == "random" {
        let mut r: Vec<(String, JfId)> = keyed
            .into_iter()
            .map(|(_, e)| (JfId::new_random().to_n(), e))
            .collect();
        r.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        keyed = r.into_iter().map(|(_, e)| (Key::Num(0), e)).collect();
    } else {
        // Stable, so equal keys keep their order.
        keyed.sort_by(|a, b| {
            let o = a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal);
            if desc { o.reverse() } else { o }
        });
    }
    let order: Vec<JfId> = keyed.into_iter().map(|(_, e)| e).collect();
    s.db.set_playlist_order(id, &order).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /Playlists/{id}/Users`.
async fn users(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, None)?;
    let (_, info) = editable(&s, &v, id).await?;
    Ok(Json(shares_json(&info).into()))
}

async fn user_share(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, uid)): Path<(JfId, JfId)>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, None)?;
    let (_, info) = visible(&s, &v, id).await?;
    // The owner can always edit. Jellyfin Web asks for the owner's entry
    // before it shows "Remove from playlist" and logs an error on a 404.
    if Some(uid) == info.owner_user_id {
        return Ok(Json(json!({"UserId": uid, "CanEdit": true})));
    }
    let (u, e) = info
        .shares
        .iter()
        .find(|(u, _)| *u == uid)
        .ok_or(ApiError::NotFound)?;
    Ok(Json(json!({"UserId": u, "CanEdit": e})))
}

/// Only the owner (or an admin) changes who a playlist is shared with.
async fn owned(s: &AppState, v: &Viewer, id: JfId) -> ApiResult<PlaylistInfo> {
    let (_, info) = visible(s, v, id).await?;
    if !(v.is_admin || v.user == info.owner_user_id) {
        return Err(ApiError::Forbidden);
    }
    Ok(info)
}

async fn set_share(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, uid)): Path<(JfId, JfId)>,
    body: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, None)?;
    let info = owned(&s, &v, id).await?;
    let b = body_json(&body);
    let can_edit = field(&b, "CanEdit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut shares: Vec<(JfId, bool)> =
        info.shares.into_iter().filter(|(u, _)| *u != uid).collect();
    shares.push((uid, can_edit));
    s.db.update_playlist(id, None, None, Some(&shares)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_share(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, uid)): Path<(JfId, JfId)>,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, None)?;
    let info = owned(&s, &v, id).await?;
    let shares: Vec<(JfId, bool)> = info.shares.into_iter().filter(|(u, _)| *u != uid).collect();
    s.db.update_playlist(id, None, None, Some(&shares)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Delete a playlist the caller owns (or any, for an admin). Reached
/// through `DELETE /Items/{id}`.
pub(crate) async fn delete_owned(s: &AppState, auth: &Authed, id: JfId) -> ApiResult<StatusCode> {
    let v = viewer(auth, None)?;
    owned(s, &v, id).await?;
    s.db.delete_playlist(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Fails unless the caller may delete this playlist.
pub(crate) async fn check_owned(s: &AppState, auth: &Authed, id: JfId) -> ApiResult<()> {
    let v = viewer(auth, None)?;
    owned(s, &v, id).await?;
    Ok(())
}

/// Whether an item is a playlist (for `DELETE /Items/{id}`).
pub(crate) async fn is_playlist(s: &AppState, id: JfId) -> ApiResult<bool> {
    Ok(s.db
        .item(id)
        .await?
        .is_some_and(|i| i.kind == ItemKind::Playlist))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_like_the_fork() {
        let ids: Vec<JfId> = (0..5).map(|_| JfId::new_random()).collect();
        let mut order = ids.clone();
        apply_moves(&mut order, &mut [(ids[4], 0)]);
        assert_eq!(order, [ids[4], ids[0], ids[1], ids[2], ids[3]]);
        let mut order = ids.clone();
        apply_moves(&mut order, &mut [(ids[0], 9), (ids[1], 0)]);
        assert_eq!(order, [ids[1], ids[2], ids[3], ids[4], ids[0]]);
    }
}
