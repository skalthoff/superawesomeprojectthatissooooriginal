//! `GET /Sessions` and client capability reports.

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::dto::session_dto;
use crate::error::ApiResult;
use crate::item_dto::{DtoOptions, item_dtos};
use crate::query::Q;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/sessions", get(sessions))
        .route("/sessions/capabilities", post(capabilities))
        .route("/sessions/capabilities/full", post(full_capabilities))
}

async fn sessions(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let window = q.int::<i64>("ActiveWithinSeconds").unwrap_or(15 * 60);
    let list = session_list(&s, &auth, window, q.str("DeviceId")).await?;
    Ok(Json(Value::Array(list)))
}

/// The sessions active within `window` seconds that the caller may see.
pub(crate) async fn session_list(
    s: &AppState,
    auth: &Authed,
    window: i64,
    device: Option<&str>,
) -> ApiResult<Vec<Value>> {
    let since = chrono::Utc::now() - chrono::Duration::seconds(window);
    let settings = s.settings().await;
    let mut out = Vec::new();
    for session in s.db.sessions_since(since).await? {
        // Non-admins only see their own sessions.
        if !auth.is_admin() && Some(session.user_id) != auth.user_id() {
            continue;
        }
        if let Some(d) = device
            && d != session.device_id
        {
            continue;
        }
        let Some(user) = s.db.user_by_id(session.user_id).await? else {
            continue;
        };
        let mut v = session_dto(&session, &user, &settings);
        let sid = crate::hub::session_id(&session.token);
        let remote = s.hub.is_connected(&sid).await;
        v["Id"] = json!(sid);
        v["SupportsRemoteControl"] = json!(remote);
        if let Some(live) = s.sessions.get(&session.token).await {
            if !live.capabilities.is_null() {
                // What the client sent, over defaults for what it left out.
                if let (Some(caps), Some(sent)) = (
                    v["Capabilities"].as_object_mut(),
                    live.capabilities.as_object(),
                ) {
                    for (k, x) in sent {
                        if !x.is_null() || !caps.contains_key(k) {
                            caps.insert(k.clone(), x.clone());
                        }
                    }
                } else {
                    v["Capabilities"] = live.capabilities.clone();
                }
                for k in [
                    "PlayableMediaTypes",
                    "SupportedCommands",
                    "SupportsMediaControl",
                ] {
                    if let Some(x) = live.capabilities.get(k) {
                        v[k] = x.clone();
                    }
                }
            }
            if let Some(p) = live.playing
                && let Some(item) = s.db.item(p.item_id).await?
            {
                let dto = item_dtos(
                    s,
                    Some(user.id),
                    std::slice::from_ref(&item),
                    &DtoOptions::default(),
                )
                .await?;
                v["NowPlayingItem"] = dto.into_iter().next().unwrap_or_default();
                v["PlayState"] = json!({
                    "PositionTicks": p.position_ticks,
                    "CanSeek": true,
                    "IsPaused": p.is_paused,
                    "IsMuted": false,
                    "MediaSourceId": p.media_source_id,
                    "AudioStreamIndex": p.audio_stream_index,
                    "SubtitleStreamIndex": p.subtitle_stream_index,
                    "PlayMethod": p.play_method.as_deref().unwrap_or("DirectPlay"),
                    "RepeatMode": "RepeatNone",
                    "PlaybackOrder": "Default",
                    "PlaySessionId": p.play_session_id,
                });
                // The dashboard's device cards and the player's "Playback
                // Info" show this; without it every stream looked direct.
                if p.play_method.as_deref() == Some("Transcode") {
                    let job = p
                        .play_session_id
                        .as_deref()
                        .and_then(|ps| s.transcoder.jobs().into_iter().find(|j| j.owner == ps));
                    let accel = job.as_ref().map(|j| {
                        if j.tier.contains("qsv") {
                            "QSV"
                        } else if j.tier.contains("vaapi") {
                            "VAAPI"
                        } else {
                            "none"
                        }
                    });
                    v["TranscodingInfo"] = json!({
                        "IsVideoDirect": job.as_ref().is_some_and(|j| j.video_direct),
                        "IsAudioDirect": job.as_ref().is_some_and(|j| j.audio_direct),
                        "HardwareAccelerationType": accel,
                        "TranscodeReasons": [],
                    });
                }
            }
        }
        out.push(v);
    }
    Ok(out)
}

async fn capabilities(State(s): State<AppState>, auth: Authed, q: Q) -> StatusCode {
    let caps = serde_json::json!({
        "PlayableMediaTypes": q.list("PlayableMediaTypes"),
        "SupportedCommands": q.list("SupportedCommands"),
        "SupportsMediaControl": q.bool("SupportsMediaControl").unwrap_or(false),
        "SupportsPersistentIdentifier": q.bool("SupportsPersistentIdentifier").unwrap_or(true),
    });
    s.sessions.set_capabilities(&auth, caps).await;
    StatusCode::NO_CONTENT
}

async fn full_capabilities(
    State(s): State<AppState>,
    auth: Authed,
    body: Option<Json<Value>>,
) -> StatusCode {
    if let Some(Json(caps)) = body {
        s.sessions.set_capabilities(&auth, caps).await;
    }
    StatusCode::NO_CONTENT
}
