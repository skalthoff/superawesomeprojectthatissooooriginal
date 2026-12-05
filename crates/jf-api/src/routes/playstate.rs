//! Played state, favourites, ratings, playback reports and display
//! preferences.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_db::{PlayEvent, PlayEventKind, PlaybackStop, UserData};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::user_data_dto;
use crate::query::Q;
use crate::routes::items::{Viewer, viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/userplayeditems/{id}",
            post(mark_played).delete(mark_unplayed),
        )
        .route(
            "/users/{uid}/playeditems/{id}",
            post(user_mark_played).delete(user_mark_unplayed),
        )
        .route("/userfavoriteitems/{id}", post(favorite).delete(unfavorite))
        .route(
            "/users/{uid}/favoriteitems/{id}",
            post(user_favorite).delete(user_unfavorite),
        )
        .route("/useritems/{id}/rating", post(rate).delete(unrate))
        .route(
            "/users/{uid}/items/{id}/rating",
            post(user_rate).delete(user_unrate),
        )
        .route(
            "/useritems/{id}/userdata",
            get(get_user_data).post(post_user_data),
        )
        .route(
            "/users/{uid}/items/{id}/userdata",
            get(user_get_user_data).post(user_post_user_data),
        )
        .route("/sessions/playing", post(playing))
        .route("/sessions/playing/progress", post(progress))
        .route("/sessions/playing/stopped", post(stopped))
        // Pre-10.x reports with everything in the query; still served.
        .route("/playingitems/{id}", post(legacy_start).delete(legacy_stop))
        .route("/playingitems/{id}/progress", post(legacy_progress))
        .route(
            "/users/{uid}/playingitems/{id}",
            post(user_legacy_start).delete(user_legacy_stop),
        )
        .route(
            "/users/{uid}/playingitems/{id}/progress",
            post(user_legacy_progress),
        )
        .route(
            "/sessions/playing/ping",
            post(|_: Authed| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/displaypreferences/{id}",
            get(get_display_prefs).post(post_display_prefs),
        )
}

fn user_of(v: &Viewer) -> ApiResult<JfId> {
    v.user
        .ok_or_else(|| ApiError::BadRequest("a user is required".into()))
}

async fn data_dto(state: &AppState, v: &Viewer, id: JfId) -> ApiResult<Json<Value>> {
    let user = user_of(v)?;
    let item = visible_item(state, v, id).await?;
    let d = state.db.user_data(user, &[id]).await?;
    let counts = if item.kind.is_folder() {
        let by_season = item.kind == jf_core::item::ItemKind::Season;
        state
            .db
            .episode_counts(user, &[id], by_season)
            .await?
            .remove(&id)
    } else {
        None
    };
    Ok(Json(user_data_dto(&item, d.get(&id), counts.as_ref())))
}

/// The item's user data after a change, also pushed to the user's other
/// devices.
async fn changed(state: &AppState, v: &Viewer, id: JfId) -> ApiResult<Json<Value>> {
    changed_because(state, v, id, "UpdateUserData").await
}

async fn changed_because(
    state: &AppState,
    v: &Viewer,
    id: JfId,
    reason: &str,
) -> ApiResult<Json<Value>> {
    let dto = data_dto(state, v, id).await?;
    if let Some(user) = v.user {
        state.hub.user_data_changed(user, dto.0.clone()).await;
        user_data_saved(state, user, id, &dto.0, reason).await;
    }
    Ok(dto)
}

/// The "user data saved" webhook: played, favourite, position.
async fn user_data_saved(state: &AppState, user: JfId, id: JfId, dto: &Value, reason: &str) {
    use jf_webhook::{Data, NotificationType};
    if !crate::events::wanted(state, NotificationType::UserDataSaved).await {
        return;
    }
    let (Ok(Some(u)), Ok(Some(item))) = (state.db.user_by_id(user).await, state.db.item(id).await)
    else {
        return;
    };
    let mut d = Data::new(NotificationType::UserDataSaved);
    crate::events::add_item(state, &mut d, &item).await;
    crate::events::add_user(&mut d, &u);
    d.set("SaveReason", reason);
    d.set("Played", dto["Played"].as_bool().unwrap_or(false));
    d.set("IsFavorite", dto["IsFavorite"].as_bool().unwrap_or(false));
    d.set("PlayCount", dto["PlayCount"].as_i64().unwrap_or(0));
    d.set(
        "PlaybackPositionTicks",
        dto["PlaybackPositionTicks"].as_i64().unwrap_or(0),
    );
    d.opt("Rating", dto["Rating"].as_f64());
    d.opt("Likes", dto["Likes"].as_bool());
    crate::events::emit(state, d).await;
}

/// The playback webhooks: started, progress, stopped.
async fn playback_webhook(
    s: &AppState,
    auth: &Authed,
    kind: jf_webhook::NotificationType,
    item: JfId,
    r: &PlaybackReport,
    played_to_completion: Option<bool>,
) {
    use jf_webhook::Data;
    if !crate::events::wanted(s, kind).await {
        return;
    }
    let Some((user, session)) = auth.user.as_ref() else {
        return;
    };
    let Ok(Some(item)) = s.db.item(item).await else {
        return;
    };
    // Theme songs and trailers aren't playback anyone wants to hear about.
    if item.extra_type.is_some() {
        return;
    }
    let mut d = Data::new(kind);
    crate::events::add_item(s, &mut d, &item).await;
    crate::events::add_playback(
        &mut d,
        r.position_ticks.unwrap_or(0),
        r.is_paused,
        r.play_method.as_deref(),
    );
    d.opt("MediaSourceId", r.media_source_id.clone());
    crate::events::add_session(&mut d, user, session);
    d.opt("PlayedToCompletion", played_to_completion);
    crate::events::emit(s, d).await;
}

async fn set_played(
    state: &AppState,
    v: &Viewer,
    id: JfId,
    played: bool,
    q: &Q,
) -> ApiResult<Json<Value>> {
    let user = user_of(v)?;
    visible_item(state, v, id).await?;
    let at = q
        .str("DatePlayed")
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&chrono::Utc));
    state.db.set_played(user, id, played, at).await?;
    changed(state, v, id).await
}

async fn mark_played(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    set_played(&s, &v, id, true, &q).await
}

async fn mark_unplayed(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    set_played(&s, &v, id, false, &q).await
}

async fn user_mark_played(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    set_played(&s, &v, id, true, &q).await
}

async fn user_mark_unplayed(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    set_played(&s, &v, id, false, &q).await
}

async fn set_favorite(
    state: &AppState,
    auth: &Authed,
    v: &Viewer,
    id: JfId,
    fav: bool,
) -> ApiResult<Json<Value>> {
    let user = user_of(v)?;
    visible_item(state, v, id).await?;
    state.db.set_favorite(user, id, fav).await?;
    log_event(
        state,
        auth,
        user,
        id,
        if fav {
            PlayEventKind::Favorite
        } else {
            PlayEventKind::Unfavorite
        },
        None,
    )
    .await;
    changed(state, v, id).await
}

async fn favorite(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    set_favorite(&s, &auth, &v, id, true).await
}

async fn unfavorite(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    set_favorite(&s, &auth, &v, id, false).await
}

async fn user_favorite(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    set_favorite(&s, &auth, &v, id, true).await
}

async fn user_unfavorite(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    set_favorite(&s, &auth, &v, id, false).await
}

async fn set_rating(
    state: &AppState,
    v: &Viewer,
    id: JfId,
    likes: Option<bool>,
) -> ApiResult<Json<Value>> {
    let user = user_of(v)?;
    visible_item(state, v, id).await?;
    let rating = likes.map(|l| if l { 10.0 } else { 0.0 });
    state.db.set_rating(user, id, rating).await?;
    changed(state, v, id).await
}

async fn rate(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    set_rating(&s, &v, id, q.bool("Likes")).await
}

async fn unrate(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    set_rating(&s, &v, id, None).await
}

async fn user_rate(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    set_rating(&s, &v, id, q.bool("Likes")).await
}

async fn user_unrate(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    set_rating(&s, &v, id, None).await
}

async fn get_user_data(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    data_dto(&s, &v, id).await
}

async fn user_get_user_data(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    data_dto(&s, &v, id).await
}

/// `UpdateUserItemDataDto`: only the fields sent change.
#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct UpdateUserData {
    rating: Option<f64>,
    played: Option<bool>,
    play_count: Option<i64>,
    is_favorite: Option<bool>,
    likes: Option<bool>,
    last_played_date: Option<chrono::DateTime<chrono::Utc>>,
    playback_position_ticks: Option<i64>,
}

async fn update_user_data(
    state: &AppState,
    v: &Viewer,
    id: JfId,
    u: UpdateUserData,
) -> ApiResult<Json<Value>> {
    let user = user_of(v)?;
    visible_item(state, v, id).await?;
    let mut d: UserData = state
        .db
        .user_data(user, &[id])
        .await?
        .remove(&id)
        .unwrap_or_default();
    if let Some(r) = u.rating {
        d.rating = Some(r);
    } else if let Some(l) = u.likes {
        d.rating = Some(if l { 10.0 } else { 0.0 });
    }
    if let Some(p) = u.played {
        d.played = p;
    }
    if let Some(c) = u.play_count {
        d.play_count = c;
    }
    if let Some(f) = u.is_favorite {
        d.is_favorite = f;
    }
    if let Some(t) = u.last_played_date {
        d.last_played_at = Some(t);
    }
    if let Some(p) = u.playback_position_ticks {
        d.playback_position_ticks = p.max(0);
    }
    state.db.put_user_data(user, id, &d).await?;
    changed(state, v, id).await
}

async fn post_user_data(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
    Json(u): Json<UpdateUserData>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    update_user_data(&s, &v, id, u).await
}

async fn user_post_user_data(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
    Json(u): Json<UpdateUserData>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, Some(uid))?;
    update_user_data(&s, &v, id, u).await
}

/// `PlaybackStartInfo`, `PlaybackProgressInfo` and `PlaybackStopInfo`
/// share these fields.
#[derive(Deserialize, Default, Debug)]
#[serde(rename_all = "PascalCase", default)]
pub struct PlaybackReport {
    pub item_id: Option<JfId>,
    pub position_ticks: Option<i64>,
    pub play_session_id: Option<String>,
    pub media_source_id: Option<String>,
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_index: Option<i32>,
    pub is_paused: bool,
    pub play_method: Option<String>,
    pub event_name: Option<String>,
    pub failed: bool,
    pub is_muted: bool,
    pub volume_level: Option<i32>,
    pub can_seek: Option<bool>,
    pub repeat_mode: Option<String>,
    pub playback_order: Option<String>,
    pub live_stream_id: Option<String>,
    pub next_media_type: Option<String>,
}

async fn log_event(
    state: &AppState,
    auth: &Authed,
    user: JfId,
    item: JfId,
    kind: PlayEventKind,
    r: Option<&PlaybackReport>,
) {
    let duration = state
        .db
        .item(item)
        .await
        .ok()
        .flatten()
        .and_then(|i| i.run_time_ticks);
    let mut detail = r.map(|r| {
        json!({
            "MediaSourceId": r.media_source_id,
            "AudioStreamIndex": r.audio_stream_index,
            "SubtitleStreamIndex": r.subtitle_stream_index,
            "PlayMethod": r.play_method,
        })
    });
    // What Playback Reporting keeps for each playback.
    if matches!(kind, PlayEventKind::Stop | PlayEventKind::Finish)
        && let Some(d) = detail.as_mut()
    {
        let so_far = state
            .db
            .playback_so_far(
                user,
                item,
                r.and_then(|r| r.play_session_id.as_deref()),
                auth.client.device_id.as_deref(),
                chrono::Utc::now(),
            )
            .await
            .unwrap_or_default();
        d["PlayDuration"] = so_far.seconds.into();
        d["PlayStarted"] = so_far.started.map(|t| t.to_rfc3339()).into();
        // Stop reports don't say how it played; the start and progress
        // reports did.
        d["PlaybackMethod"] = r
            .and_then(|r| r.play_method.clone())
            .or(so_far.play_method)
            .unwrap_or_else(|| "DirectPlay".into())
            .into();
        d["DeviceName"] = auth.client.device.clone().into();
    }
    let e = PlayEvent {
        user_id: user,
        item_id: item,
        kind,
        play_session_id: r.and_then(|r| r.play_session_id.as_deref()),
        device_id: auth.client.device_id.as_deref(),
        client: auth.client.client.as_deref(),
        position_ticks: r.and_then(|r| r.position_ticks),
        duration_ticks: duration,
        detail,
    };
    if let Err(err) = state.db.record_play_event(&e).await {
        tracing::warn!(error = %err, "recording play event");
    }
}

/// Close playbacks whose player stopped reporting without saying it
/// stopped (closed tab, crash, a file the browser couldn't decode), as if
/// it had: progress is saved and the play is logged.
pub(crate) async fn close_stale_playbacks(state: &AppState, quiet: chrono::Duration) {
    for (token, user, np) in state.sessions.take_stale(quiet).await {
        close_playback(state, &token, user, np, "NoReports").await;
    }
}

/// Stop a playback the player never reported stopped, at its last known
/// position, with the usual resume and played rules.
async fn close_playback(
    state: &AppState,
    token: &str,
    user: JfId,
    np: crate::live::NowPlaying,
    reason: &str,
) {
    {
        let session = state.db.session(token).await.ok().flatten();
        let item = state.db.item(np.item_id).await.ok().flatten();
        let name = item.as_ref().map(|i| i.name.clone()).unwrap_or_default();
        let run_time = item.and_then(|i| i.run_time_ticks);
        // Without a runtime there's no telling it was finished: keep the
        // position only.
        let stopped = match run_time {
            Some(_) => {
                state
                    .db
                    .playback_stopped(
                        user,
                        np.item_id,
                        PlaybackStop {
                            position_ticks: Some(np.position_ticks),
                            run_time_ticks: run_time,
                        },
                    )
                    .await
            }
            None => state
                .db
                .set_progress(user, np.item_id, np.position_ticks)
                .await
                .map(|()| false),
        };
        let played = match stopped {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "closing a playback nobody stopped");
                return;
            }
        };
        let device_id = session.as_ref().map(|s| s.device_id.as_str());
        let so_far = state
            .db
            .playback_so_far(
                user,
                np.item_id,
                np.play_session_id.as_deref(),
                device_id,
                np.updated,
            )
            .await
            .unwrap_or_default();
        let e = PlayEvent {
            user_id: user,
            item_id: np.item_id,
            kind: if played {
                PlayEventKind::Finish
            } else {
                PlayEventKind::Stop
            },
            play_session_id: np.play_session_id.as_deref(),
            device_id,
            client: session.as_ref().map(|s| s.client.as_str()),
            position_ticks: Some(np.position_ticks),
            duration_ticks: run_time,
            detail: Some(json!({
                "MediaSourceId": np.media_source_id,
                "PlayDuration": so_far.seconds,
                "PlayStarted": so_far.started.map(|t| t.to_rfc3339()),
                "PlaybackMethod": so_far.play_method.unwrap_or_else(|| "DirectPlay".into()),
                "DeviceName": session.as_ref().map(|s| s.device_name.clone()),
                "StopReason": reason,
            })),
        };
        if let Err(err) = state.db.record_play_event(&e).await {
            tracing::warn!(error = %err, "recording play event");
        }
        let position_secs = np.position_ticks / 10_000_000;
        if reason == "NewPlayback" {
            tracing::info!(item = %np.item_id, %name, position_secs, %user, "player started something else without stopping this; closed it");
        } else {
            tracing::info!(item = %np.item_id, %name, position_secs, %user, "closed a playback whose player stopped reporting");
        }
    }
}

/// The user and item a report is about. Items the user can't see are
/// ignored, so a report can't reveal a hidden library's item through the
/// session list.
async fn report_target(
    s: &AppState,
    auth: &Authed,
    r: &PlaybackReport,
) -> ApiResult<Option<(JfId, JfId)>> {
    let Some(user) = auth.user_id() else {
        return Ok(None);
    };
    let Some(item) = r
        .item_id
        .or_else(|| r.media_source_id.as_deref().and_then(|m| m.parse().ok()))
    else {
        return Ok(None);
    };
    let v = viewer(auth, None)?;
    match visible_item(s, &v, item).await {
        Ok(_) => Ok(Some((user, item))),
        Err(ApiError::NotFound | ApiError::Forbidden) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The activity log's "is playing" / "has finished playing" entry.
async fn playback_activity(s: &AppState, auth: &Authed, user: JfId, item: JfId, stopped: bool) {
    if let Ok(Some(i)) = s.db.item(item).await {
        let device = auth.client.device.as_deref().unwrap_or("Unknown device");
        crate::activity::playback_entry(s, user, &i, device, stopped).await;
    }
}

async fn playing(
    State(s): State<AppState>,
    auth: Authed,
    Json(r): Json<PlaybackReport>,
) -> ApiResult<StatusCode> {
    report_start(&s, &auth, &r).await
}

async fn report_start(s: &AppState, auth: &Authed, r: &PlaybackReport) -> ApiResult<StatusCode> {
    if let Some((user, item)) = report_target(s, auth, r).await? {
        log_event(s, auth, user, item, PlayEventKind::Start, Some(r)).await;
        if let Some((token, prev_user, prev)) = s.sessions.started(auth, item, r).await {
            close_playback(s, &token, prev_user, prev, "NewPlayback").await;
        }
        if let Err(e) = s.db.playback_started(user, item).await {
            tracing::warn!(error = %e, "counting a play");
        }
        remember_tracks(s, user, item, r).await;
        playback_activity(s, auth, user, item, false).await;
        playback_webhook(
            s,
            auth,
            jf_webhook::NotificationType::PlaybackStart,
            item,
            r,
            None,
        )
        .await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Remember the tracks a video plays with, so the next start picks them
/// again (upstream's `RememberAudioSelections` and
/// `RememberSubtitleSelections`; turning one off forgets the pick).
async fn remember_tracks(s: &AppState, user: JfId, item: JfId, r: &PlaybackReport) {
    if r.audio_stream_index.is_none() && r.subtitle_stream_index.is_none() {
        return;
    }
    let Ok(Some(i)) = s.db.item(item).await else {
        return;
    };
    if i.kind.media_type() != Some("Video") {
        return;
    }
    let prefs = crate::stream_select::prefs_for(s, Some(user)).await;
    let pick = |remember: bool, v: Option<i32>| match (remember, v) {
        (true, Some(v)) => Some(Some(v)),
        (true, None) => None,
        (false, _) => Some(None),
    };
    if let Err(e) =
        s.db.set_track_picks(
            user,
            item,
            pick(prefs.remember_audio, r.audio_stream_index),
            pick(prefs.remember_subtitles, r.subtitle_stream_index),
        )
        .await
    {
        tracing::warn!(error = %e, "could not remember track picks");
    }
}

async fn progress(
    State(s): State<AppState>,
    auth: Authed,
    Json(r): Json<PlaybackReport>,
) -> ApiResult<StatusCode> {
    report_progress(&s, &auth, &r).await
}

/// Users sharing the reporting device (`POST /Sessions/{id}/User/{userId}`):
/// their played state follows its playback, as upstream.
async fn extra_users(s: &AppState, auth: &Authed) -> Vec<JfId> {
    let Some((_, sess)) = auth.user.as_ref() else {
        return Vec::new();
    };
    s.sessions
        .get(&sess.token)
        .await
        .map(|l| l.additional_users.into_iter().map(|(u, _)| u).collect())
        .unwrap_or_default()
}

async fn report_progress(s: &AppState, auth: &Authed, r: &PlaybackReport) -> ApiResult<StatusCode> {
    if let Some((user, item)) = report_target(s, auth, r).await? {
        remember_tracks(s, user, item, r).await;
        if let Some(p) = r.position_ticks {
            s.db.set_progress(user, item, p).await?;
            for extra in extra_users(s, auth).await {
                // A joined user's data never fails the device's report.
                if let Err(e) = s.db.set_progress(extra, item, p).await {
                    tracing::warn!(error = %e, user = %extra, "saving a joined user's progress");
                }
            }
            // Other devices (and the web client's own cards) update their
            // resume bars from this, as with Jellyfin.
            if let Ok(v) = viewer(auth, None)
                && let Ok(dto) = data_dto(s, &v, item).await
            {
                s.hub.user_data_changed(user, dto.0).await;
            }
        }
        let kind = match r
            .event_name
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("pause") => Some(PlayEventKind::Pause),
            Some("unpause") => Some(PlayEventKind::Resume),
            _ => None,
        };
        if let Some(k) = kind {
            log_event(s, auth, user, item, k, Some(r)).await;
        }
        s.sessions.progress(auth, item, r).await;
        playback_webhook(
            s,
            auth,
            jf_webhook::NotificationType::PlaybackProgress,
            item,
            r,
            None,
        )
        .await;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn stopped(
    State(s): State<AppState>,
    auth: Authed,
    Json(r): Json<PlaybackReport>,
) -> ApiResult<StatusCode> {
    report_stop(&s, &auth, &r).await
}

async fn report_stop(s: &AppState, auth: &Authed, r: &PlaybackReport) -> ApiResult<StatusCode> {
    // The player left: its encodes stop now rather than when they idle
    // out. Their segments stay cached for coming back.
    if let Some(ps) = r.play_session_id.as_deref().filter(|p| !p.is_empty()) {
        s.transcoder.stop_owner(ps);
    }
    if let Some((user, item)) = report_target(s, auth, r).await? {
        let extras = extra_users(s, auth).await;
        s.sessions.stopped(auth).await;
        if r.failed {
            return Ok(StatusCode::NO_CONTENT);
        }
        let run_time = s.db.item(item).await?.and_then(|i| i.run_time_ticks);
        let played =
            s.db.playback_stopped(
                user,
                item,
                PlaybackStop {
                    position_ticks: r.position_ticks,
                    run_time_ticks: run_time,
                },
            )
            .await?;
        for extra in extras {
            let stop = PlaybackStop {
                position_ticks: r.position_ticks,
                run_time_ticks: run_time,
            };
            if let Err(e) = s.db.playback_stopped(extra, item, stop).await {
                tracing::warn!(error = %e, user = %extra, "saving a joined user's playback");
            }
        }
        let kind = if played {
            PlayEventKind::Finish
        } else {
            PlayEventKind::Stop
        };
        log_event(s, auth, user, item, kind, Some(r)).await;
        playback_activity(s, auth, user, item, true).await;
        playback_webhook(
            s,
            auth,
            jf_webhook::NotificationType::PlaybackStop,
            item,
            r,
            Some(played),
        )
        .await;
        let v = viewer(auth, None)?;
        let _ = changed_because(s, &v, item, "PlaybackFinished").await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// A legacy `/PlayingItems/{id}` report: everything is in the query.
fn legacy_report(item: JfId, q: &Q) -> PlaybackReport {
    PlaybackReport {
        item_id: Some(item),
        position_ticks: q.int("PositionTicks"),
        play_session_id: q.str("PlaySessionId").map(Into::into),
        media_source_id: q.str("MediaSourceId").map(Into::into),
        audio_stream_index: q.int("AudioStreamIndex"),
        subtitle_stream_index: q.int("SubtitleStreamIndex"),
        is_paused: q.bool("IsPaused").unwrap_or(false),
        play_method: q.str("PlayMethod").map(Into::into),
        is_muted: q.bool("IsMuted").unwrap_or(false),
        volume_level: q.int("VolumeLevel"),
        can_seek: q.bool("CanSeek"),
        repeat_mode: q.str("RepeatMode").map(Into::into),
        live_stream_id: q.str("LiveStreamId").map(Into::into),
        next_media_type: q.str("NextMediaType").map(Into::into),
        ..PlaybackReport::default()
    }
}

async fn legacy_start(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<StatusCode> {
    report_start(&s, &auth, &legacy_report(id, &q)).await
}

async fn legacy_progress(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<StatusCode> {
    report_progress(&s, &auth, &legacy_report(id, &q)).await
}

async fn legacy_stop(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<StatusCode> {
    report_stop(&s, &auth, &legacy_report(id, &q)).await
}

/// The `/Users/{userId}/PlayingItems/…` forms report for the caller; the
/// user in the path must be them (or the caller an admin), as elsewhere.
async fn user_legacy_start(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
    q: Q,
) -> ApiResult<StatusCode> {
    viewer(&auth, Some(uid))?;
    report_start(&s, &auth, &legacy_report(id, &q)).await
}

async fn user_legacy_progress(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
    q: Q,
) -> ApiResult<StatusCode> {
    viewer(&auth, Some(uid))?;
    report_progress(&s, &auth, &legacy_report(id, &q)).await
}

async fn user_legacy_stop(
    State(s): State<AppState>,
    auth: Authed,
    Path((uid, id)): Path<(JfId, JfId)>,
    q: Q,
) -> ApiResult<StatusCode> {
    viewer(&auth, Some(uid))?;
    report_stop(&s, &auth, &legacy_report(id, &q)).await
}

fn default_display_prefs(id: &str, client: &str) -> Value {
    json!({
        "Id": id,
        "ViewType": "",
        "SortBy": "SortName",
        "IndexBy": "",
        "RememberIndexing": false,
        "PrimaryImageHeight": 250,
        "PrimaryImageWidth": 250,
        "CustomPrefs": {},
        "ScrollDirection": "Horizontal",
        "ShowBackdrop": true,
        "RememberSorting": false,
        "SortOrder": "Ascending",
        "ShowSidebar": false,
        "Client": client,
    })
}

async fn get_display_prefs(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<String>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let client = q.str("Client").unwrap_or("emby").to_owned();
    let Some(user) = v.user else {
        return Ok(Json(default_display_prefs(&id, &client)));
    };
    let stored = s.db.display_preferences(user, &id, &client).await?;
    Ok(Json(
        stored.unwrap_or_else(|| default_display_prefs(&id, &client)),
    ))
}

async fn post_display_prefs(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<String>,
    q: Q,
    Json(body): Json<Value>,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let user = user_of(&v)?;
    let client = q.str("Client").unwrap_or("emby").to_owned();
    s.db.set_display_preferences(user, &id, &client, &body)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
