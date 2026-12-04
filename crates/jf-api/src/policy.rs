//! Enforcing `UserPolicy`: what each account may do, beyond which
//! libraries it sees (that is `routes::items::viewer`).
//!
//! The policy is stored as Jellyfin's JSON. A key the stored policy lacks
//! takes upstream's default (`dto::default_policy`), so accounts made
//! before a key existed behave as upstream's would.

use std::net::SocketAddr;

use axum::extract::ConnectInfo;
use axum::http::request::Parts;
use chrono::{Datelike, Timelike};
use jf_core::id::JfId;
use jf_db::User;
use serde_json::{Value, json};

use crate::auth::{Authed, is_admin};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// A policy value, or upstream's default for it.
fn value(user: &User, key: &str) -> Value {
    match user.policy.get(key) {
        Some(v) if !v.is_null() => v.clone(),
        _ => crate::dto::default_policy(is_admin(user))
            .get(key)
            .cloned()
            .unwrap_or(Value::Null),
    }
}

/// A yes/no permission.
pub fn flag(user: &User, key: &str) -> bool {
    value(user, key).as_bool().unwrap_or(false)
}

fn int(user: &User, key: &str) -> i64 {
    value(user, key).as_i64().unwrap_or(0)
}

/// A list of ids or names, compared case-insensitively and without dashes
/// (ids arrive in both forms).
fn list(user: &User, key: &str) -> Vec<String> {
    value(user, key)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| s.replace('-', "").to_ascii_lowercase())
        .collect()
}

fn listed(user: &User, key: &str, id: &str) -> bool {
    let id = id.replace('-', "").to_ascii_lowercase();
    list(user, key).contains(&id)
}

/// Whether the caller has a permission. API keys have every permission,
/// as upstream.
pub fn allows(auth: &Authed, key: &str) -> bool {
    auth.user.as_ref().is_none_or(|(u, _)| flag(u, key))
}

/// The caller's permission, or 403.
pub fn require(auth: &Authed, key: &str) -> ApiResult<()> {
    if allows(auth, key) {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

// ---------------------------------------------------------------- Playback

/// `EnableMediaPlayback`: streams, downloads and `PlaybackInfo`.
pub fn require_playback(auth: &Authed) -> ApiResult<()> {
    require(auth, "EnableMediaPlayback")
}

/// Narrow what `PlaybackInfo` may offer a video: without remuxing no
/// stream copy, and without video transcoding nothing that re-encodes.
/// Without audio transcoding any HLS plan might need to re-encode the
/// audio, so the client is left to play the file itself (upstream forces
/// an audio copy the client may not decode; this is the safe side).
pub fn limit_video_playback(auth: &Authed, req: &mut jf_transcode::PlaybackRequest) {
    if !allows(auth, "EnablePlaybackRemuxing") {
        req.enable_direct_stream = false;
    }
    if !allows(auth, "EnableVideoPlaybackTranscoding") {
        req.enable_transcoding = false;
    }
    if !allows(auth, "EnableAudioPlaybackTranscoding") {
        req.enable_direct_stream = false;
        req.enable_transcoding = false;
    }
}

/// Upstream's flags on each `MediaSource` after the decision.
pub fn mark_sources(auth: &Authed, is_audio: bool, sources: &mut [Value]) {
    let remux = allows(auth, "EnablePlaybackRemuxing");
    let video_tc = allows(auth, "EnableVideoPlaybackTranscoding");
    let audio_tc = allows(auth, "EnableAudioPlaybackTranscoding");
    for src in sources {
        if is_audio {
            if !audio_tc {
                src["SupportsTranscoding"] = false.into();
            }
            continue;
        }
        if !remux {
            src["SupportsDirectStream"] = false.into();
        }
        if !remux && !video_tc && !audio_tc {
            src["SupportsTranscoding"] = false.into();
        }
    }
}

/// An HLS request that would re-encode video needs
/// `EnableVideoPlaybackTranscoding`; one that copies it needs remuxing.
pub fn check_hls(auth: &Authed, target: &jf_transcode::decision::Target) -> ApiResult<()> {
    require_playback(auth)?;
    if matches!(
        target.audio,
        Some(jf_transcode::decision::AudioTarget::Encode { .. })
    ) {
        require(auth, "EnableAudioPlaybackTranscoding")?;
    }
    match target.video {
        jf_transcode::decision::VideoTarget::Copy => {
            if allows(auth, "EnablePlaybackRemuxing")
                || allows(auth, "EnableVideoPlaybackTranscoding")
            {
                Ok(())
            } else {
                Err(ApiError::Forbidden)
            }
        }
        _ => require(auth, "EnableVideoPlaybackTranscoding"),
    }
}

/// Whether music may be transcoded for this caller; when not, the
/// universal endpoint sends the file as it is.
pub fn may_transcode_audio(auth: &Authed) -> bool {
    allows(auth, "EnableAudioPlaybackTranscoding")
}

/// `EnableContentDownloading`.
pub fn require_download(auth: &Authed) -> ApiResult<()> {
    require(auth, "EnableContentDownloading")
}

// ---------------------------------------------------------------- Deletion

/// Upstream's `IsAuthorizedToDelete`: everywhere with
/// `EnableContentDeletion`, otherwise only in the libraries listed in
/// `EnableContentDeletionFromFolders`.
pub fn user_may_delete(user: &User, library: Option<JfId>) -> bool {
    flag(user, "EnableContentDeletion")
        || library.is_some_and(|l| listed(user, "EnableContentDeletionFromFolders", &l.to_n()))
}

pub fn may_delete(auth: &Authed, library: Option<JfId>) -> bool {
    auth.user
        .as_ref()
        .is_none_or(|(u, _)| user_may_delete(u, library))
}

/// Upstream's `BoxSet.IsAuthorizedToDelete`: collections are deleted by
/// admins and collection managers, whatever the deletion settings.
pub fn user_may_manage_collections(user: &User) -> bool {
    is_admin(user) || flag(user, "EnableCollectionManagement")
}

pub fn may_manage_collections(auth: &Authed) -> bool {
    auth.user
        .as_ref()
        .is_none_or(|(u, _)| user_may_manage_collections(u))
}

/// Per-user item flags: `PlayAccess`, `CanDownload`, and `CanDelete` for
/// what can be deleted here (collections; media files are removed on disk).
pub async fn apply_to_dtos(
    state: &AppState,
    user: Option<JfId>,
    items: &[jf_db::Item],
    dtos: &mut [Value],
) -> ApiResult<()> {
    let Some(uid) = user else { return Ok(()) };
    let Some(user) = state.db.user_by_id(uid).await? else {
        return Ok(());
    };
    let play = flag(&user, "EnableMediaPlayback");
    let download = flag(&user, "EnableContentDownloading");
    for (item, dto) in items.iter().zip(dtos.iter_mut()) {
        if !play {
            dto["PlayAccess"] = "None".into();
        }
        if !download {
            dto["CanDownload"] = false.into();
        }
        if item.kind == jf_core::item::ItemKind::BoxSet {
            dto["CanDelete"] = user_may_manage_collections(&user).into();
        }
    }
    Ok(())
}

// ----------------------------------------------------------- Remote control

/// Whether the caller may send commands to a session of `owner`: their
/// own, anyone's as an admin or API key, or with
/// `EnableRemoteControlOfOtherUsers`.
pub fn may_control(auth: &Authed, owner: Option<JfId>) -> bool {
    match &auth.user {
        None => true,
        Some((u, _)) => {
            is_admin(u) || owner == Some(u.id) || flag(u, "EnableRemoteControlOfOtherUsers")
        }
    }
}

// --------------------------------------------------------- Signing in

/// Checks made when a session starts, in upstream's order: access
/// schedule, device, and the session limit. (Remote access is checked
/// with the password, and on every request after.)
pub async fn check_sign_in(
    state: &AppState,
    user: &User,
    device_id: Option<&str>,
) -> ApiResult<()> {
    if !schedule_allows(user, chrono::Local::now().naive_local()) {
        tracing::info!(user = %user.name, "sign-in refused: outside the user's access schedule");
        return Err(ApiError::Forbidden);
    }
    // A client that leaves out its device id signs in as "unknown", which
    // a device allowlist doesn't cover.
    let dev = device_id.unwrap_or("unknown");
    if !may_use_device(user, dev) {
        tracing::info!(user = %user.name, device = dev, "sign-in refused: device not allowed");
        return Err(ApiError::Forbidden);
    }
    let max = int(user, "MaxActiveSessions");
    if max >= 1 {
        // Signing in again on a device replaces its session, so it doesn't
        // count against the limit.
        let since = chrono::Utc::now() - chrono::Duration::seconds(ACTIVE_SESSION_SECS);
        let active = state
            .db
            .sessions_since(since)
            .await?
            .iter()
            .filter(|s| s.user_id == user.id && Some(s.device_id.as_str()) != device_id)
            .count();
        if i64::try_from(active).unwrap_or(i64::MAX) >= max {
            tracing::info!(user = %user.name, active, max, "sign-in refused: session limit reached");
            return Err(ApiError::Forbidden);
        }
    }
    Ok(())
}

/// Sessions used within this long count as active, as in `GET /Sessions`.
const ACTIVE_SESSION_SECS: i64 = 15 * 60;

/// `EnableAllDevices` / `EnabledDevices`. Admins may use any device.
pub fn may_use_device(user: &User, device_id: &str) -> bool {
    is_admin(user) || flag(user, "EnableAllDevices") || listed(user, "EnabledDevices", device_id)
}

/// Upstream's `IsParentalScheduleAllowed`: no schedules, or one covering
/// `now` (server local time). Hours are fractional (`17.5` is 17:30).
pub fn schedule_allows(user: &User, now: chrono::NaiveDateTime) -> bool {
    let schedules = value(user, "AccessSchedules");
    let Some(list) = schedules.as_array().filter(|l| !l.is_empty()) else {
        return true;
    };
    let hour = f64::from(now.hour()) + f64::from(now.minute()) / 60.0;
    let day = now.weekday();
    list.iter().any(|s| {
        let start = s["StartHour"].as_f64().unwrap_or(0.0);
        let end = s["EndHour"].as_f64().unwrap_or(0.0);
        day_matches(s["DayOfWeek"].as_str().unwrap_or_default(), day)
            && hour >= start
            && hour <= end
    })
}

fn day_matches(spec: &str, day: chrono::Weekday) -> bool {
    use chrono::Weekday::{Sat, Sun};
    match spec.to_ascii_lowercase().as_str() {
        "everyday" => true,
        "weekday" => !matches!(day, Sat | Sun),
        "weekend" => matches!(day, Sat | Sun),
        other => {
            let name = match day {
                chrono::Weekday::Mon => "monday",
                chrono::Weekday::Tue => "tuesday",
                chrono::Weekday::Wed => "wednesday",
                chrono::Weekday::Thu => "thursday",
                chrono::Weekday::Fri => "friday",
                Sat => "saturday",
                Sun => "sunday",
            };
            other == name
        }
    }
}

/// Checks on every request of a signed-in user (upstream's default
/// authorization handler): remote access, then, for non-admins, the
/// access schedule.
pub fn check_request(user: &User, remote: bool) -> ApiResult<()> {
    if remote && !flag(user, "EnableRemoteAccess") {
        return Err(ApiError::Forbidden);
    }
    if !is_admin(user) && !schedule_allows(user, chrono::Local::now().naive_local()) {
        return Err(ApiError::Forbidden);
    }
    Ok(())
}

/// Whether a request comes from outside the local network. In-process
/// requests (tests) have no address and count as local.
pub fn is_remote(state: &AppState, parts: &Parts) -> bool {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(peer)| {
            let ip =
                crate::network::client_ip(peer.ip(), &parts.headers, &state.config.known_proxies);
            !crate::network::is_local(ip)
        })
}

/// Whether the request comes from outside the local network.
#[derive(Debug, Clone, Copy)]
pub struct Remote(pub bool);

impl<S> axum::extract::FromRequestParts<S> for Remote
where
    AppState: axum::extract::FromRef<S>,
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let state = <AppState as axum::extract::FromRef<S>>::from_ref(state);
        Ok(Self(is_remote(&state, parts)))
    }
}

/// A wrong password: count it, and disable the account once it reaches
/// `LoginAttemptsBeforeLockout` (-1 means never). The last enabled
/// administrator is never locked out, so the server stays manageable.
pub async fn failed_login(state: &AppState, user: &User) -> ApiResult<()> {
    let count = int(user, "InvalidLoginAttemptCount") + 1;
    let limit = int(user, "LoginAttemptsBeforeLockout");
    let mut policy = user.policy.clone();
    if !policy.is_object() {
        policy = json!({});
    }
    policy["InvalidLoginAttemptCount"] = count.into();
    if limit > 0 && count >= limit {
        let last_admin = is_admin(user)
            && !state
                .db
                .users()
                .await?
                .iter()
                .any(|u| u.id != user.id && is_admin(u) && !flag(u, "IsDisabled"));
        if last_admin {
            tracing::warn!(user = %user.name, count, "too many failed sign-ins, but this is the last administrator; not disabling");
        } else {
            tracing::warn!(user = %user.name, count, "disabling user after too many failed sign-ins");
            policy["IsDisabled"] = true.into();
        }
    }
    state.db.set_user_policy(user.id, &policy).await?;
    Ok(())
}

/// A successful sign-in clears the failure count.
pub async fn successful_login(state: &AppState, user: &User) -> ApiResult<()> {
    if int(user, "InvalidLoginAttemptCount") != 0 {
        let mut policy = user.policy.clone();
        if policy.is_object() {
            policy["InvalidLoginAttemptCount"] = 0.into();
            state.db.set_user_policy(user.id, &policy).await?;
        }
    }
    Ok(())
}

/// Clean up a policy an admin sends: web sends `0` for "default" lockout,
/// which upstream stores as 3; legacy `BlockedMediaFolders` becomes the
/// equivalent `EnabledFolders` list.
pub async fn normalize(state: &AppState, policy: &mut Value) -> ApiResult<()> {
    if policy
        .get("LoginAttemptsBeforeLockout")
        .and_then(Value::as_i64)
        == Some(0)
    {
        policy["LoginAttemptsBeforeLockout"] = 3.into();
    }
    let blocked: Vec<String> = policy
        .get("BlockedMediaFolders")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| s.replace('-', "").to_ascii_lowercase())
        .collect();
    if !blocked.is_empty() {
        let enabled: Vec<Value> = state
            .db
            .libraries()
            .await?
            .iter()
            .map(|l| l.id.to_n())
            .filter(|id| !blocked.contains(id))
            .map(Value::from)
            .collect();
        policy["EnableAllFolders"] = false.into();
        policy["EnabledFolders"] = enabled.into();
        policy["BlockedMediaFolders"] = json!([]);
    }
    Ok(())
}

// ---------------------------------------------------------- Preferences

/// Upstream's `AssertCanUpdateUser(…, restrictUserPreferences: true)`:
/// admins may change anyone; others only themselves, and only with
/// `EnableUserPreferenceAccess`.
pub fn may_update_user(auth: &Authed, target: JfId) -> ApiResult<()> {
    match &auth.user {
        None => Ok(()),
        Some((u, _)) if is_admin(u) => Ok(()),
        Some((u, _)) if u.id != target => Err(ApiError::Forbidden),
        Some((u, _)) => {
            if flag(u, "EnableUserPreferenceAccess") {
                Ok(())
            } else {
                Err(ApiError::Forbidden)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(policy: Value) -> User {
        User {
            id: JfId::new_random(),
            name: "kid".into(),
            password_hash: None,
            policy,
            configuration: json!({}),
            created_at: chrono::Utc::now(),
            last_login_at: None,
            last_activity_at: None,
            image_path: None,
            image_modified_at: None,
        }
    }

    fn at(s: &str) -> chrono::NaiveDateTime {
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn missing_keys_take_upstream_defaults() {
        let u = user(json!({}));
        assert!(flag(&u, "EnableMediaPlayback"));
        assert!(!flag(&u, "EnableContentDeletion"));
        assert!(!flag(&u, "EnableRemoteControlOfOtherUsers"));
        let admin = user(json!({"IsAdministrator": true}));
        assert!(flag(&admin, "EnableContentDeletion"));
    }

    #[test]
    fn schedules_cover_days_and_fractional_hours() {
        // 2026-12-05 is a Saturday.
        let u = user(json!({"AccessSchedules": [
            {"DayOfWeek": "Weekend", "StartHour": 9.0, "EndHour": 20.5},
            {"DayOfWeek": "Monday", "StartHour": 17.0, "EndHour": 18.0},
        ]}));
        assert!(schedule_allows(&u, at("2026-12-05 09:00")));
        assert!(schedule_allows(&u, at("2026-12-05 20:30")));
        assert!(!schedule_allows(&u, at("2026-12-05 20:31")));
        assert!(!schedule_allows(&u, at("2026-12-04 12:00")));
        assert!(schedule_allows(&u, at("2026-12-07 17:45")));
        assert!(schedule_allows(
            &user(json!({"AccessSchedules": []})),
            at("2026-12-04 03:00")
        ));
    }

    #[test]
    fn devices_and_deletion_folders_match_either_id_form() {
        let lib = JfId::new_random();
        let u = user(json!({
            "EnableAllDevices": false,
            "EnabledDevices": ["TV-1"],
            "EnableContentDeletionFromFolders": [lib.to_string()],
        }));
        assert!(may_use_device(&u, "tv-1"));
        assert!(!may_use_device(&u, "phone"));
        assert!(user_may_delete(&u, Some(lib)));
        assert!(!user_may_delete(&u, Some(JfId::new_random())));
        assert!(!user_may_delete(&u, None));
    }
}
