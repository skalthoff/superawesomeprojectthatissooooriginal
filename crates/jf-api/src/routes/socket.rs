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
                let list = session_list(&s, &auth, 15 * 60, None).await.unwrap_or_default();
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
        Some(_) => Err(ApiError::Forbidden),
    }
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
    // Only offer items the caller can see.
    let v = viewer(&auth, None)?;
    for i in &ids {
        crate::routes::items::visible_item(&s, &v, *i).await?;
    }
    send(
        &s,
        &id,
        "Play",
        json!({
            "ItemIds": ids,
            "StartPositionTicks": q.int::<i64>("StartPositionTicks"),
            "PlayCommand": q.str("PlayCommand").unwrap_or("PlayNow"),
            "MediaSourceId": q.str("MediaSourceId"),
            "AudioStreamIndex": q.int::<i32>("AudioStreamIndex"),
            "SubtitleStreamIndex": q.int::<i32>("SubtitleStreamIndex"),
            "StartIndex": q.int::<i32>("StartIndex"),
            "ControllingUserId": controller(&auth),
        }),
    )
    .await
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
    send(
        &s,
        &id,
        "Playstate",
        json!({
            "Command": command,
            "SeekPositionTicks": q.int::<i64>("SeekPositionTicks"),
            "ControllingUserId": controller(&auth),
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
