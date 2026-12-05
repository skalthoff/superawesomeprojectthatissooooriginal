//! `GET /Sessions`, client capability reports, what a device is looking
//! at, and extra users sharing a device.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_db::Session;
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::dto::session_dto;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::{DtoOptions, item_dtos};
use crate::query::Q;
use crate::routes::items::{viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/sessions", get(sessions))
        .route("/sessions/capabilities", post(capabilities))
        .route("/sessions/capabilities/full", post(full_capabilities))
        .route("/sessions/viewing", post(report_viewing))
        .route(
            "/sessions/{id}/user/{user}",
            post(add_user).delete(remove_user),
        )
}

async fn sessions(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let window = q.int::<i64>("ActiveWithinSeconds").unwrap_or(15 * 60);
    let controllable = q.id("ControllableByUserId")?;
    // Like upstream, only an admin may ask on someone else's behalf.
    if let Some(c) = controllable
        && !auth.is_admin()
        && auth.user_id() != Some(c)
    {
        return Err(ApiError::Forbidden);
    }
    let list = session_list(&s, &auth, window, q.str("DeviceId"), controllable).await?;
    Ok(Json(Value::Array(list)))
}

/// A stored session by its public id.
pub(crate) async fn session_by_id(s: &AppState, sid: &str) -> ApiResult<Option<Session>> {
    let all = s.db.sessions_since(chrono::DateTime::UNIX_EPOCH).await?;
    Ok(all
        .into_iter()
        .find(|x| crate::hub::session_id(&x.token) == sid))
}

/// The session a request names by id (which the caller must own, unless an
/// admin), or the caller's own when it names none.
async fn named_or_own(s: &AppState, auth: &Authed, sid: Option<&str>) -> ApiResult<Session> {
    match sid.filter(|x| !x.is_empty()) {
        None => auth
            .user
            .as_ref()
            .map(|(_, sess)| sess.clone())
            .ok_or_else(|| ApiError::BadRequest("a session is required".into())),
        Some(sid) => {
            let sess = session_by_id(s, sid).await?.ok_or(ApiError::NotFound)?;
            if !auth.is_admin() && auth.user_id() != Some(sess.user_id) {
                return Err(ApiError::Forbidden);
            }
            Ok(sess)
        }
    }
}

fn policy_flag(auth: &Authed, key: &str) -> bool {
    match &auth.user {
        None => true,
        Some((u, _)) => crate::policy::flag(u, key),
    }
}

/// The sessions active within `window` seconds that the caller may see.
///
/// With `controllable_by`, as upstream: only sessions that can be remote
/// controlled, limited to the caller's own (as main or extra user) unless
/// they may control other users' devices.
pub(crate) async fn session_list(
    s: &AppState,
    auth: &Authed,
    window: i64,
    device: Option<&str>,
    controllable_by: Option<JfId>,
) -> ApiResult<Vec<Value>> {
    let since = chrono::Utc::now() - chrono::Duration::seconds(window);
    let settings = s.settings().await;
    let me = auth.user_id();
    let admin = auth.is_admin();
    let control_others = admin || policy_flag(auth, "EnableRemoteControlOfOtherUsers");
    if let Some(c) = controllable_by
        && s.db.user_by_id(c).await?.is_none()
    {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for session in s.db.sessions_since(since).await? {
        if let Some(d) = device
            && !d.eq_ignore_ascii_case(&session.device_id)
        {
            continue;
        }
        let live = s.sessions.get(&session.token).await;
        let extra = live
            .as_ref()
            .map(|l| l.additional_users.clone())
            .unwrap_or_default();
        let mine = me.is_some_and(|m| m == session.user_id || extra.iter().any(|(u, _)| *u == m));
        let sid = crate::hub::session_id(&session.token);
        let remote = s.hub.is_connected(&sid).await;
        if controllable_by.is_some() {
            if !remote || !(control_others || mine) {
                continue;
            }
        } else if !admin && !mine {
            // Non-admins only see sessions they are part of.
            continue;
        }
        let Some(user) = s.db.user_by_id(session.user_id).await? else {
            continue;
        };
        let mut v = session_dto(&session, &user, &settings);
        v["Id"] = json!(sid);
        v["SupportsRemoteControl"] = json!(remote);
        v["AdditionalUsers"] = extra
            .iter()
            .map(|(id, name)| json!({ "UserId": id, "UserName": name }))
            .collect();
        if let Some(live) = live {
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
            if let Some(viewing) = live.now_viewing
                && let Some(item) = s.db.item(viewing).await?
            {
                let dto = item_dtos(
                    s,
                    Some(user.id),
                    std::slice::from_ref(&item),
                    &DtoOptions::default(),
                )
                .await?;
                v["NowViewingItem"] = dto.into_iter().next().unwrap_or_default();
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
                    "CanSeek": p.can_seek,
                    "IsPaused": p.is_paused,
                    "IsMuted": p.is_muted,
                    "VolumeLevel": p.volume_level,
                    "MediaSourceId": p.media_source_id,
                    "AudioStreamIndex": p.audio_stream_index,
                    "SubtitleStreamIndex": p.subtitle_stream_index,
                    "PlayMethod": p.play_method.as_deref().unwrap_or("DirectPlay"),
                    "RepeatMode": p.repeat_mode.as_deref().unwrap_or("RepeatNone"),
                    "PlaybackOrder": p.playback_order.as_deref().unwrap_or("Default"),
                    "PlaySessionId": p.play_session_id,
                });
                // The dashboard's device cards and the player's "Playback
                // Info" show this; without it every stream looked direct.
                if p.play_method.as_deref() == Some("Transcode") {
                    let job = p
                        .play_session_id
                        .as_deref()
                        .and_then(|ps| s.transcoder.jobs().into_iter().find(|j| j.owner == ps));
                    // Upstream tells only admins how the server encodes.
                    let accel = job.as_ref().map(|j| {
                        if !admin {
                            "none"
                        } else if j.tier.contains("qsv") {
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

/// `POST /Sessions/Viewing?sessionId=&itemId=`: what a device's user is
/// looking at, shown on the dashboard's device cards.
async fn report_viewing(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<StatusCode> {
    let item = q
        .id("ItemId")?
        .ok_or_else(|| ApiError::BadRequest("ItemId is required".into()))?;
    let sess = named_or_own(&s, &auth, q.str("SessionId")).await?;
    let v = viewer(&auth, None)?;
    visible_item(&s, &v, item).await?;
    s.sessions
        .update_token(&sess.token, sess.user_id, |l| l.now_viewing = Some(item))
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /Sessions/{id}/User/{userId}`: another user joins a device, so
/// their played state follows what it plays.
async fn add_user(
    State(s): State<AppState>,
    auth: Authed,
    Path((sid, user)): Path<(String, JfId)>,
) -> ApiResult<StatusCode> {
    let sess = named_or_own(&s, &auth, Some(&sid)).await?;
    if sess.user_id == user {
        return Err(ApiError::BadRequest(
            "the user is already the session's main user".into(),
        ));
    }
    let u = s.db.user_by_id(user).await?.ok_or(ApiError::NotFound)?;
    s.sessions
        .update_token(&sess.token, sess.user_id, |l| {
            if !l.additional_users.iter().any(|(id, _)| *id == user) {
                l.additional_users.push((user, u.name.clone()));
            }
        })
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /Sessions/{id}/User/{userId}`.
async fn remove_user(
    State(s): State<AppState>,
    auth: Authed,
    Path((sid, user)): Path<(String, JfId)>,
) -> ApiResult<StatusCode> {
    let sess = named_or_own(&s, &auth, Some(&sid)).await?;
    if sess.user_id == user {
        return Err(ApiError::BadRequest(
            "the session's main user can't be removed".into(),
        ));
    }
    s.sessions
        .update_token(&sess.token, sess.user_id, |l| {
            l.additional_users.retain(|(id, _)| *id != user);
        })
        .await;
    Ok(StatusCode::NO_CONTENT)
}

async fn capabilities(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<StatusCode> {
    if auth.user.is_none() && q.str("Id").is_none() {
        // An API key has no session to describe.
        return Ok(StatusCode::NO_CONTENT);
    }
    let sess = named_or_own(&s, &auth, q.str("Id")).await?;
    let playable = q.list("PlayableMediaTypes");
    let commands = q.list("SupportedCommands");
    let media_control = q.bool("SupportsMediaControl").unwrap_or(false);
    let persistent = q.bool("SupportsPersistentIdentifier").unwrap_or(true);
    let caps = json!({
        "PlayableMediaTypes": canonical(&playable, MEDIA_TYPES),
        "SupportedCommands": canonical(&commands, COMMANDS),
        "SupportsMediaControl": media_control,
        "SupportsPersistentIdentifier": persistent,
    });
    s.sessions
        .update_token(&sess.token, sess.user_id, |l| l.capabilities = caps)
        .await;
    Ok(StatusCode::NO_CONTENT)
}

async fn full_capabilities(
    State(s): State<AppState>,
    auth: Authed,
    q: Q,
    body: Option<Json<Value>>,
) -> ApiResult<StatusCode> {
    if auth.user.is_none() && q.str("Id").is_none() {
        return Ok(StatusCode::NO_CONTENT);
    }
    let sess = named_or_own(&s, &auth, q.str("Id")).await?;
    if let Some(Json(mut caps)) = body {
        if let Some(p) = caps.get_mut("DeviceProfile") {
            normalize_device_profile(p);
        }
        for (key, known) in [
            ("SupportedCommands", COMMANDS),
            ("PlayableMediaTypes", MEDIA_TYPES),
        ] {
            if let Some(list) = caps.get(key).and_then(Value::as_array) {
                let names: Vec<String> = list
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                caps[key] = json!(canonical(&names, known));
            }
        }
        s.sessions
            .update_token(&sess.token, sess.user_id, |l| l.capabilities = caps)
            .await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Jellyfin's `GeneralCommandType` names.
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
/// Jellyfin's `MediaType` names.
const MEDIA_TYPES: &[&str] = &["Unknown", "Video", "Audio", "Photo", "Book"];

/// Names as Jellyfin's enum parsing reads them: case-insensitively, in
/// its spelling. Unknown names are dropped (they would break clients
/// that decode the session list strictly, like the Kotlin SDK).
fn canonical(names: &[String], known: &[&'static str]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for n in names {
        if let Some(k) = known.iter().find(|k| k.eq_ignore_ascii_case(n.trim()))
            && !out.contains(k)
        {
            out.push(k);
        }
    }
    out
}

/// Fill in what a `DeviceProfile` left out the way Jellyfin's model
/// defaults do, so it reads back as a complete profile. The Kotlin SDK
/// (Android, Android TV) fails to decode `/Sessions` otherwise.
fn normalize_device_profile(p: &mut Value) {
    fn defaults(v: &mut Value, fields: &[(&str, Value)]) {
        if let Some(o) = v.as_object_mut() {
            for (k, d) in fields {
                if o.get(*k).is_none_or(Value::is_null) {
                    o.insert((*k).to_owned(), d.clone());
                }
            }
        }
    }
    fn each(p: &mut Value, list: &str, fields: &[(&str, Value)]) {
        if let Some(items) = p.get_mut(list).and_then(Value::as_array_mut) {
            for i in items {
                defaults(i, fields);
            }
        }
    }
    if !p.is_object() {
        return;
    }
    defaults(
        p,
        &[
            ("DirectPlayProfiles", json!([])),
            ("TranscodingProfiles", json!([])),
            ("ContainerProfiles", json!([])),
            ("CodecProfiles", json!([])),
            ("SubtitleProfiles", json!([])),
        ],
    );
    each(p, "DirectPlayProfiles", &[("Container", json!(""))]);
    each(
        p,
        "TranscodingProfiles",
        &[
            ("Container", json!("")),
            ("VideoCodec", json!("")),
            ("AudioCodec", json!("")),
            ("Protocol", json!("http")),
            ("EstimateContentLength", json!(false)),
            ("EnableMpegtsM2TsMode", json!(false)),
            ("TranscodeSeekInfo", json!("Auto")),
            ("CopyTimestamps", json!(false)),
            ("Context", json!("Streaming")),
            ("EnableSubtitlesInManifest", json!(false)),
            ("MinSegments", json!(0)),
            ("SegmentLength", json!(0)),
            ("BreakOnNonKeyFrames", json!(false)),
            ("Conditions", json!([])),
        ],
    );
    each(
        p,
        "ContainerProfiles",
        &[("Conditions", json!([])), ("Container", json!(""))],
    );
    each(
        p,
        "CodecProfiles",
        &[("Conditions", json!([])), ("ApplyConditions", json!([]))],
    );
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    #[test]
    fn sparse_profiles_get_defaults() {
        let mut p = json!({
            "DirectPlayProfiles": [{"Type": "Audio", "AudioCodec": "flac"}],
            "TranscodingProfiles": [{"Type": "Audio", "Container": "mp3", "Protocol": "hls"}],
        });
        normalize_device_profile(&mut p);
        assert_eq!(p["DirectPlayProfiles"][0]["Container"], "");
        assert_eq!(p["TranscodingProfiles"][0]["AudioCodec"], "");
        assert_eq!(p["TranscodingProfiles"][0]["Protocol"], "hls");
        assert_eq!(p["CodecProfiles"], json!([]));
        assert_eq!(p["SubtitleProfiles"], json!([]));
        let sent = [
            "Playstate".to_owned(),
            "Bogus".into(),
            "playstate".into(),
            "Play".into(),
        ];
        assert_eq!(canonical(&sent, COMMANDS), ["PlayState", "Play"]);
    }
}
