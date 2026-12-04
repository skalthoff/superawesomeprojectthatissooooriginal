//! `/socket` and remote control: `POST /Sessions/{id}/Playing`,
//! `/Playing/{command}`, `/Command`, `/Message` and `/System/{command}`.

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{ItemQuery, ItemSort};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::hub::{message, session_id};
use crate::query::Q;
use crate::routes::items::viewer;
use crate::routes::sessions::session_list;
use crate::state::AppState;

/// How long a client may stay silent before we drop it; clients send
/// `KeepAlive` at half this.
const KEEP_ALIVE_SECS: u64 = 60;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/socket", get(socket))
        .route("/sessions/{id}/playing", post(play))
        .route("/sessions/{id}/playing/{command}", post(playstate))
        .route("/sessions/{id}/command", post(general_command))
        .route("/sessions/{id}/command/{command}", post(named_command))
        .route("/sessions/{id}/system/{command}", post(named_command))
        .route("/sessions/{id}/message", post(display_message))
        .route("/sessions/{id}/viewing", post(display_content))
}

async fn socket(
    State(s): State<AppState>,
    auth: Authed,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    let v = viewer(&auth, None)?;
    let sid = auth
        .user
        .as_ref()
        .map(|(_, sess)| session_id(&sess.token))
        .unwrap_or_default();
    Ok(ws.on_upgrade(move |socket| run(s, auth, sid, v.user, v.libraries, socket)))
}

async fn run(
    s: AppState,
    auth: Authed,
    sid: String,
    user: Option<jf_core::id::JfId>,
    libraries: Option<Vec<jf_core::id::JfId>>,
    mut socket: WebSocket,
) {
    let (conn, mut rx) = s.hub.connect(sid, user, libraries).await;
    if auth.is_admin() {
        s.hub.mark_admin(conn).await;
    }
    let hello = message("ForceKeepAlive", json!(KEEP_ALIVE_SECS));
    if socket.send(Message::Text(hello.into())).await.is_err() {
        s.hub.disconnect(conn).await;
        return;
    }
    // "SessionsStart" asks for the session list every N ms.
    let mut sessions_every: Option<tokio::time::Interval> = None;
    // "ScheduledTasksInfoStart" does the same for the task list, which the
    // dashboard's Scheduled Tasks page and scan button show progress from.
    let mut tasks_every: Option<tokio::time::Interval> = None;
    // "ActivityLogEntryStart": the dashboard's activity list refetches
    // when told a new entry was written.
    let mut activity: Option<tokio::sync::broadcast::Receiver<()>> = None;
    let mut idle = tokio::time::interval(Duration::from_secs(KEEP_ALIVE_SECS * 2));
    idle.tick().await;
    // A logged-out session loses its socket within this long.
    let mut recheck = tokio::time::interval(Duration::from_secs(30));
    recheck.tick().await;
    loop {
        let sessions_tick = async {
            match sessions_every.as_mut() {
                Some(i) => {
                    i.tick().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        let tasks_tick = async {
            match tasks_every.as_mut() {
                Some(i) => {
                    i.tick().await;
                }
                None => std::future::pending::<()>().await,
            }
        };
        let activity_tick = async {
            match activity.as_mut() {
                Some(r) => {
                    use tokio::sync::broadcast::error::RecvError;
                    match r.recv().await {
                        Ok(()) | Err(RecvError::Lagged(_)) => true,
                        Err(RecvError::Closed) => false,
                    }
                }
                None => std::future::pending::<bool>().await,
            }
        };
        tokio::select! {
            out = rx.recv() => {
                let Some(out) = out else { break };
                if socket.send(Message::Text(out.into())).await.is_err() {
                    break;
                }
            }
            incoming = socket.recv() => {
                let text = match incoming {
                    Some(Ok(Message::Text(t))) => t.to_string(),
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => continue,
                };
                idle.reset();
                let Ok(m) = serde_json::from_str::<Value>(&text) else { continue };
                match m["MessageType"].as_str().unwrap_or_default() {
                    "KeepAlive" => {
                        // Counts as activity, so a connected device stays
                        // in the session list.
                        if !still_valid(&s, &auth).await {
                            break;
                        }
                        let reply = message("KeepAlive", Value::Null);
                        if socket.send(Message::Text(reply.into())).await.is_err() {
                            break;
                        }
                    }
                    "SessionsStart" => {
                        // Data is "initialDelayMs,intervalMs".
                        let every = m["Data"]
                            .as_str()
                            .and_then(|d| d.split(',').nth(1))
                            .and_then(|n| n.trim().parse::<u64>().ok())
                            .unwrap_or(1500)
                            .max(1000);
                        sessions_every = Some(tokio::time::interval(Duration::from_millis(every)));
                    }
                    "SessionsStop" => sessions_every = None,
                    "ScheduledTasksInfoStart" if auth.is_admin() => {
                        let every = m["Data"]
                            .as_str()
                            .and_then(|d| d.split(',').nth(1))
                            .and_then(|n| n.trim().parse::<u64>().ok())
                            .unwrap_or(1500)
                            .max(1000);
                        tasks_every = Some(tokio::time::interval(Duration::from_millis(every)));
                    }
                    "ScheduledTasksInfoStop" => tasks_every = None,
                    "ActivityLogEntryStart" if auth.is_admin() => {
                        activity = Some(s.activity_feed.subscribe());
                    }
                    "ActivityLogEntryStop" => activity = None,
                    _ => {}
                }
            }
            open = activity_tick => {
                if !open {
                    activity = None;
                    continue;
                }
                let msg = message("ActivityLogEntry", json!([]));
                if socket.send(Message::Text(msg.into())).await.is_err() {
                    break;
                }
            }
            () = tasks_tick => {
                let list = Value::Array(s.tasks.infos(&s).await);
                let msg = message("ScheduledTasksInfo", list);
                if socket.send(Message::Text(msg.into())).await.is_err() {
                    break;
                }
            }
            () = sessions_tick => {
                let list = session_list(&s, &auth, 15 * 60, None, None).await.unwrap_or_default();
                let msg = message("Sessions", Value::Array(list));
                if socket.send(Message::Text(msg.into())).await.is_err() {
                    break;
                }
            }
            _ = idle.tick() => break,
            _ = recheck.tick() => {
                if !still_valid(&s, &auth).await {
                    break;
                }
            }
        }
    }
    s.hub.disconnect(conn).await;
}

/// Whether the socket's session or API key still exists; also marks the
/// session as active.
async fn still_valid(s: &AppState, auth: &Authed) -> bool {
    match &auth.user {
        Some((_, sess)) => matches!(s.db.touch_session(&sess.token).await, Ok(Some(_))),
        None => match auth.client.token.as_deref() {
            Some(t) => s.db.is_api_key(t).await.unwrap_or(false),
            None => false,
        },
    }
}

/// The caller may control a session of their own, or any as an admin or
/// with `EnableRemoteControlOfOtherUsers`.
async fn target(s: &AppState, auth: &Authed, id: &str) -> ApiResult<()> {
    match s.hub.session_user(id).await {
        None => Err(ApiError::NotFound),
        Some(owner) if crate::policy::may_control(auth, owner) => Ok(()),
        Some(_) if joined(s, auth, id).await? => Ok(()),
        Some(_) => Err(ApiError::Forbidden),
    }
}

/// Whether the caller has joined the session as an additional user, which
/// lets them control it, as upstream's `ContainsUser`.
async fn joined(s: &AppState, auth: &Authed, id: &str) -> ApiResult<bool> {
    let Some(me) = auth.user_id() else {
        return Ok(false);
    };
    let Some(sess) = crate::routes::sessions::session_by_id(s, id).await? else {
        return Ok(false);
    };
    Ok(s.sessions
        .get(&sess.token)
        .await
        .is_some_and(|l| l.additional_users.iter().any(|(u, _)| *u == me)))
}

async fn send(s: &AppState, id: &str, kind: &str, data: Value) -> ApiResult<StatusCode> {
    if s.hub.send_to_session(id, &message(kind, data)).await {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

fn controller(auth: &Authed) -> Value {
    auth.user_id().map_or(Value::Null, |u| json!(u))
}

async fn play(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<String>,
    q: Q,
) -> ApiResult<StatusCode> {
    target(&s, &auth, &id).await?;
    let ids = q.ids("ItemIds");
    if ids.is_empty() {
        return Err(ApiError::BadRequest("ItemIds is required".into()));
    }
    let start_ticks = q.int::<i64>("StartPositionTicks");
    let start_index = q.int::<i32>("StartIndex");
    let media_source = q.str("MediaSourceId");
    let audio = q.int::<i32>("AudioStreamIndex");
    let subtitle = q.int::<i32>("SubtitleStreamIndex");
    let command = q.str("PlayCommand").unwrap_or("PlayNow");
    // Only offer items the caller can see.
    let v = viewer(&auth, None)?;
    for i in &ids {
        if s.db.item(*i).await?.is_some() {
            crate::routes::items::visible_item(&s, &v, *i).await?;
        }
    }
    let target_user = s.hub.session_user(&id).await.flatten();
    let (ids, command) = expand_play(&s, &v, &ids, command, target_user).await?;
    if ids.is_empty() {
        return Err(ApiError::NotFound);
    }
    send(
        &s,
        &id,
        "Play",
        json!({
            "ItemIds": ids,
            "StartPositionTicks": start_ticks,
            "PlayCommand": command,
            "MediaSourceId": media_source,
            "AudioStreamIndex": audio,
            "SubtitleStreamIndex": subtitle,
            "StartIndex": start_index,
            "ControllingUserId": controller(&auth),
        }),
    )
    .await
}

/// What a play command plays, as upstream's `SendPlayCommand`: folders,
/// albums, series, playlists, collections and artists play their contents,
/// an instant mix plays a mix and a shuffle is shuffled here (both then go
/// out as `PlayNow`), and a single episode plays on through its series when
/// the receiving user lets episodes auto-play.
async fn expand_play(
    s: &AppState,
    v: &crate::routes::items::Viewer,
    ids: &[JfId],
    command: &str,
    target_user: Option<JfId>,
) -> ApiResult<(Vec<JfId>, String)> {
    let mut out = Vec::new();
    let mut command = command.to_owned();
    if command.eq_ignore_ascii_case("PlayInstantMix") {
        for id in ids {
            out.extend(crate::routes::recommend::instant_mix_ids(s, v, *id).await?);
        }
        return Ok((out, "PlayNow".into()));
    }
    for id in ids {
        out.extend(playable(s, v, *id).await?);
    }
    if command.eq_ignore_ascii_case("PlayShuffle") {
        // Random ids make a fair shuffle without another dependency.
        out.sort_by_cached_key(|_| JfId::new_random().to_n());
        command = "PlayNow".into();
    }
    if let [one] = out.as_slice()
        && let Some(item) = s.db.item(*one).await?
        && item.kind == ItemKind::Episode
        && let Some(series) = item.series_id
        && auto_play_next(s, target_user.or(v.user)).await?
    {
        let episodes = series_episodes(s, v, series).await?;
        if let Some(pos) = episodes.iter().position(|e| e == one) {
            out = episodes[pos..].to_vec();
        }
    }
    Ok((out, command))
}

async fn auto_play_next(s: &AppState, user: Option<JfId>) -> ApiResult<bool> {
    let Some(user) = user else { return Ok(false) };
    Ok(s.db
        .user_by_id(user)
        .await?
        .and_then(|u| u.configuration.get("EnableNextEpisodeAutoPlay")?.as_bool())
        .unwrap_or(true))
}

fn scoped(v: &crate::routes::items::Viewer) -> ItemQuery {
    ItemQuery {
        library_ids: v.libraries.clone(),
        user_id: v.user,
        ..ItemQuery::default()
    }
}

async fn series_episodes(
    s: &AppState,
    v: &crate::routes::items::Viewer,
    series: JfId,
) -> ApiResult<Vec<JfId>> {
    let q = ItemQuery {
        series_id: Some(series),
        include_kinds: vec![ItemKind::Episode],
        sort: vec![
            (ItemSort::ParentIndexNumber, false),
            (ItemSort::IndexNumber, false),
        ],
        ..scoped(v)
    };
    Ok(s.db.query_items(&q).await?.0.iter().map(|i| i.id).collect())
}

/// The playable items behind one id.
async fn playable(
    s: &AppState,
    v: &crate::routes::items::Viewer,
    id: JfId,
) -> ApiResult<Vec<JfId>> {
    let track_order = vec![
        (ItemSort::ParentIndexNumber, false),
        (ItemSort::IndexNumber, false),
    ];
    let Some(item) = s.db.item(id).await? else {
        // Artists and genres exist only as names: play an artist's tracks.
        let q = ItemQuery {
            artist_ids: vec![id],
            include_kinds: vec![ItemKind::Audio],
            sort: [vec![(ItemSort::Album, false)], track_order].concat(),
            ..scoped(v)
        };
        return Ok(s.db.query_items(&q).await?.0.iter().map(|i| i.id).collect());
    };
    let q = match item.kind {
        ItemKind::Playlist => {
            let entries = s.db.playlist_entries(id).await?;
            return visible(s, v, entries.into_iter().map(|(_, i)| i)).await;
        }
        ItemKind::BoxSet => {
            // Members play their own contents; a collection inside a
            // collection isn't followed, so cycles can't loop.
            let members = s.db.collection_members(id).await?;
            let mut out = Vec::new();
            for m in visible(s, v, members.into_iter()).await? {
                match s.db.item(m).await? {
                    Some(i) if i.kind == ItemKind::BoxSet => {}
                    Some(i) if i.kind.is_folder() || i.kind == ItemKind::Playlist => {
                        out.extend(Box::pin(playable(s, v, m)).await?);
                    }
                    _ => out.push(m),
                }
            }
            return Ok(out);
        }
        ItemKind::Series => return series_episodes(s, v, id).await,
        ItemKind::MusicAlbum => ItemQuery {
            album_ids: vec![id],
            include_kinds: vec![ItemKind::Audio],
            sort: track_order,
            ..scoped(v)
        },
        ItemKind::MusicArtist => ItemQuery {
            artist_ids: vec![id],
            include_kinds: vec![ItemKind::Audio],
            sort: [vec![(ItemSort::Album, false)], track_order].concat(),
            ..scoped(v)
        },
        k if k.is_folder() => ItemQuery {
            parent_id: Some(id),
            recursive: true,
            is_folder: Some(false),
            sort: [track_order, vec![(ItemSort::SortName, false)]].concat(),
            ..scoped(v)
        },
        _ => return Ok(vec![id]),
    };
    Ok(s.db.query_items(&q).await?.0.iter().map(|i| i.id).collect())
}

/// The ids, in order, that the viewer may see.
async fn visible(
    s: &AppState,
    v: &crate::routes::items::Viewer,
    ids: impl Iterator<Item = JfId>,
) -> ApiResult<Vec<JfId>> {
    let mut out = Vec::new();
    for id in ids {
        match crate::routes::items::visible_item(s, v, id).await {
            Ok(_) => out.push(id),
            Err(ApiError::NotFound | ApiError::Forbidden) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(out)
}

async fn playstate(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, command)): Path<(String, String)>,
    q: Q,
) -> ApiResult<StatusCode> {
    target(&s, &auth, &id).await?;
    // Paths are lowercased; clients match on Jellyfin's spelling.
    let command = match command.as_str() {
        "stop" => "Stop",
        "pause" => "Pause",
        "unpause" => "Unpause",
        "nexttrack" => "NextTrack",
        "previoustrack" => "PreviousTrack",
        "seek" => "Seek",
        "rewind" => "Rewind",
        "fastforward" => "FastForward",
        "playpause" => "PlayPause",
        _ => return Err(ApiError::BadRequest(format!("unknown command {command}"))),
    };
    let seek = q.int::<i64>("SeekPositionTicks");
    // Upstream names the caller's user; an API key may name one.
    let controlling = match auth.user_id() {
        Some(u) => json!(u),
        None => q.str("ControllingUserId").map_or(Value::Null, |u| json!(u)),
    };
    send(
        &s,
        &id,
        "Playstate",
        json!({
            "Command": command,
            "SeekPositionTicks": seek,
            "ControllingUserId": controlling,
        }),
    )
    .await
}

async fn general_command(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<StatusCode> {
    target(&s, &auth, &id).await?;
    let name = body["Name"]
        .as_str()
        .ok_or_else(|| ApiError::BadRequest("Name is required".into()))?;
    send(
        &s,
        &id,
        "GeneralCommand",
        json!({
            "Name": name,
            "Arguments": body.get("Arguments").cloned().unwrap_or(json!({})),
            "ControllingUserId": controller(&auth),
        }),
    )
    .await
}

/// Jellyfin's `GeneralCommandType` names, keyed by their lowercase form.
const COMMANDS: &[&str] = &[
    "MoveUp",
    "MoveDown",
    "MoveLeft",
    "MoveRight",
    "PageUp",
    "PageDown",
    "PreviousLetter",
    "NextLetter",
    "ToggleOsd",
    "ToggleContextMenu",
    "Select",
    "Back",
    "TakeScreenshot",
    "SendKey",
    "SendString",
    "GoHome",
    "GoToSettings",
    "VolumeUp",
    "VolumeDown",
    "Mute",
    "Unmute",
    "ToggleMute",
    "SetVolume",
    "SetAudioStreamIndex",
    "SetSubtitleStreamIndex",
    "ToggleFullscreen",
    "DisplayContent",
    "GoToSearch",
    "DisplayMessage",
    "SetRepeatMode",
    "ChannelUp",
    "ChannelDown",
    "Guide",
    "ToggleStats",
    "PlayMediaSource",
    "PlayTrailers",
    "SetShuffleQueue",
    "PlayState",
    "PlayNext",
    "ToggleOsdMenu",
    "Play",
    "SetMaxStreamingBitrate",
    "SetPlaybackOrder",
];

async fn named_command(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, command)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    target(&s, &auth, &id).await?;
    let name = COMMANDS
        .iter()
        .find(|c| c.eq_ignore_ascii_case(&command))
        .ok_or_else(|| ApiError::BadRequest(format!("unknown command {command}")))?;
    send(
        &s,
        &id,
        "GeneralCommand",
        json!({ "Name": name, "Arguments": {}, "ControllingUserId": controller(&auth) }),
    )
    .await
}

async fn display_message(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<StatusCode> {
    target(&s, &auth, &id).await?;
    let mut args = json!({
        "Header": body["Header"].as_str().unwrap_or("Message from server"),
        "Text": body["Text"].as_str().unwrap_or_default(),
    });
    if let Some(t) = body["TimeoutMs"].as_i64() {
        args["TimeoutMs"] = json!(t.to_string());
    }
    send(
        &s,
        &id,
        "GeneralCommand",
        json!({ "Name": "DisplayMessage", "Arguments": args, "ControllingUserId": controller(&auth) }),
    )
    .await
}

/// `POST /Sessions/{id}/Viewing?itemType=&itemId=&itemName=`: tell a
/// device to show an item's page.
async fn display_content(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<String>,
    q: Q,
) -> ApiResult<StatusCode> {
    target(&s, &auth, &id).await?;
    let item_id = q
        .str("ItemId")
        .ok_or_else(|| ApiError::BadRequest("ItemId is required".into()))?;
    let item_type = q.str("ItemType").unwrap_or_default();
    let item_name = q.str("ItemName").unwrap_or_default();
    send(
        &s,
        &id,
        "GeneralCommand",
        json!({
            "Name": "DisplayContent",
            "Arguments": { "ItemId": item_id, "ItemName": item_name, "ItemType": item_type },
            "ControllingUserId": controller(&auth),
        }),
    )
    .await
}
