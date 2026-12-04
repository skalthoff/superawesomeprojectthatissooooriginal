//! Managing users: create, rename, delete, policy, settings and passwords.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_db::User;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{Admin, Authed, hash_password, is_admin, verify_password};
use crate::dto::{default_policy, user_dto};
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/users/new", post(create))
        // 12.x's UpdateUser: the user comes from `?userId=` (web's user
        // editor and profile page use this form).
        .route("/users", post(update_user_by_query))
        .route("/users/{id}/policy", post(set_policy))
        .route("/users/{id}/configuration", post(set_configuration))
        .route("/users/configuration", post(set_my_configuration))
        .route("/users/{id}/password", post(set_password))
        .route("/users/password", post(set_my_password))
}

async fn user(s: &AppState, id: JfId) -> ApiResult<User> {
    s.db.user_by_id(id).await?.ok_or(ApiError::NotFound)
}

/// The caller themself, or an admin.
fn self_or_admin(auth: &Authed, id: JfId) -> ApiResult<()> {
    if auth.is_admin() || auth.user_id() == Some(id) {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

/// Sign a user out everywhere (except the caller's own session).
async fn sign_out(s: &AppState, auth: &Authed, id: JfId) -> ApiResult<()> {
    let keep = auth.user.as_ref().map(|(_, sess)| sess.token.as_str());
    for t in s.db.end_user_sessions(id, keep).await? {
        s.hub.close_session(&crate::hub::session_id(&t)).await;
    }
    Ok(())
}

/// A user webhook (created, deleted, updated, password changed), with the
/// user as they are now (or were, when deleted).
async fn user_event(s: &AppState, kind: jf_webhook::NotificationType, u: &User) {
    use jf_webhook::NotificationType as N;
    let activity = match kind {
        N::UserCreated => Some("UserCreated"),
        N::UserDeleted => Some("UserDeleted"),
        N::UserPasswordChanged => Some("UserPasswordChanged"),
        _ => None,
    };
    if let Some(a) = activity {
        crate::activity::user_changed(s, u, a).await;
    }
    let u = match s.db.user_by_id(u.id).await {
        Ok(Some(now)) => now,
        _ => u.clone(),
    };
    let mut d = jf_webhook::Data::new(kind);
    crate::events::add_user(&mut d, &u);
    crate::events::emit(s, d).await;
}

/// Push the user as they are now to their devices (`UserUpdated`).
async fn notify_updated(s: &AppState, id: JfId) {
    if let Ok(Some(u)) = s.db.user_by_id(id).await {
        let dto = user_dto(&u, &s.settings().await);
        s.hub.user_updated(id, dto).await;
    }
}

/// How many other enabled admins there are.
async fn other_admins(s: &AppState, id: JfId) -> ApiResult<usize> {
    Ok(s.db
        .users()
        .await?
        .iter()
        .filter(|u| u.id != id && is_admin(u))
        .filter(|u| u.policy.get("IsDisabled").and_then(Value::as_bool) != Some(true))
        .count())
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct NewUser {
    name: String,
    #[serde(default)]
    password: Option<String>,
}

async fn create(
    State(s): State<AppState>,
    _: Admin,
    Json(b): Json<NewUser>,
) -> ApiResult<Json<Value>> {
    let name = b.name.trim();
    if name.is_empty() {
        return Err(ApiError::BadRequest("Name is required".into()));
    }
    let hash = match b.password.filter(|p| !p.is_empty()) {
        Some(p) => Some(hash_password(p).await?),
        None => None,
    };
    let u =
        s.db.create_user(name, hash.as_deref(), &default_policy(false), &json!({}))
            .await?;
    user_event(&s, jf_webhook::NotificationType::UserCreated, &u).await;
    Ok(Json(user_dto(&u, &s.settings().await)))
}

/// `DELETE /Users/{id}`; attached in `users.rs`, which owns the path.
pub(crate) async fn delete_user(
    State(s): State<AppState>,
    Admin(auth): Admin,
    Path(id): Path<JfId>,
) -> ApiResult<StatusCode> {
    let u = user(&s, id).await?;
    if is_admin(&u) && other_admins(&s, id).await? == 0 {
        return Err(ApiError::BadRequest(
            "the last administrator can't be deleted".into(),
        ));
    }
    // Before signing out, so their devices hear why.
    s.hub.user_deleted(id).await;
    sign_out(&s, &auth, id).await?;
    s.db.delete_user(id).await?;
    s.sessions.remove_user(id).await;
    user_event(&s, jf_webhook::NotificationType::UserDeleted, &u).await;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /Users/{id}` with a `UserDto`: the name and configuration can
/// change here. Attached in `users.rs`.
pub(crate) async fn update_user(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    Json(b): Json<Value>,
) -> ApiResult<StatusCode> {
    store_user(&s, &auth, id, &b).await
}

async fn update_user_by_query(
    State(s): State<AppState>,
    auth: Authed,
    q: Q,
    Json(b): Json<Value>,
) -> ApiResult<StatusCode> {
    let id = q
        .id("UserId")?
        .or(auth.user_id())
        .ok_or(ApiError::BadRequest("userId is required".into()))?;
    store_user(&s, &auth, id, &b).await
}

async fn store_user(s: &AppState, auth: &Authed, id: JfId, b: &Value) -> ApiResult<StatusCode> {
    self_or_admin(auth, id)?;
    let u = user(s, id).await?;
    if let Some(name) = b["Name"].as_str().map(str::trim).filter(|n| !n.is_empty())
        && name != u.name
    {
        s.db.rename_user(id, name).await?;
    }
    if let Some(c) = b.get("Configuration").filter(|c| c.is_object()) {
        s.db.set_user_configuration(id, &keep_server_keys(c, &u.configuration))
            .await?;
    }
    notify_updated(s, id).await;
    user_event(s, jf_webhook::NotificationType::UserUpdated, &u).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_policy(
    State(s): State<AppState>,
    Admin(auth): Admin,
    Path(id): Path<JfId>,
    Json(policy): Json<Value>,
) -> ApiResult<StatusCode> {
    if !policy.is_object() {
        return Err(ApiError::BadRequest("expected a UserPolicy".into()));
    }
    let u = user(&s, id).await?;
    let flag = |k: &str| policy.get(k).and_then(Value::as_bool);
    let losing_admin = is_admin(&u)
        && (flag("IsAdministrator") == Some(false) || flag("IsDisabled") == Some(true));
    if losing_admin && other_admins(&s, id).await? == 0 {
        return Err(ApiError::BadRequest(
            "at least one enabled administrator is required".into(),
        ));
    }
    // Keep fields the client left out.
    let mut merged = u.policy.clone();
    if let (Some(m), Some(p)) = (merged.as_object_mut(), policy.as_object()) {
        for (k, v) in p {
            m.insert(k.clone(), v.clone());
        }
    } else {
        merged = policy.clone();
    }
    s.db.set_user_policy(id, &merged).await?;
    notify_updated(&s, id).await;
    if flag("IsDisabled") == Some(true) {
        sign_out(&s, &auth, id).await?;
    }
    // Open sockets carry the old permissions; their devices reconnect.
    s.hub.close_user(id).await;
    user_event(&s, jf_webhook::NotificationType::UserUpdated, &u).await;
    Ok(StatusCode::NO_CONTENT)
}

/// `UserConfiguration` keys only this server uses.
const SERVER_KEYS: &[&str] = &["MaxStreamingHeight"];

/// Apps post back only the settings they know about; keep the server's
/// own (set on the Streaming resolution page).
fn keep_server_keys(config: &Value, existing: &Value) -> Value {
    let mut config = config.clone();
    for key in SERVER_KEYS {
        if config.get(key).is_none()
            && let Some(v) = existing.get(key)
        {
            config[key] = v.clone();
        }
    }
    config
}

async fn store_configuration(
    s: &AppState,
    auth: &Authed,
    id: JfId,
    config: &Value,
) -> ApiResult<StatusCode> {
    self_or_admin(auth, id)?;
    if !config.is_object() {
        return Err(ApiError::BadRequest("expected a UserConfiguration".into()));
    }
    let existing = user(s, id).await?;
    s.db.set_user_configuration(id, &keep_server_keys(config, &existing.configuration))
        .await?;
    notify_updated(s, id).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_configuration(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    Json(config): Json<Value>,
) -> ApiResult<StatusCode> {
    store_configuration(&s, &auth, id, &config).await
}

/// 10.9+: `POST /Users/Configuration?userId=`, defaulting to the caller.
async fn set_my_configuration(
    State(s): State<AppState>,
    auth: Authed,
    q: Q,
    Json(config): Json<Value>,
) -> ApiResult<StatusCode> {
    let id = q
        .id("UserId")?
        .or(auth.user_id())
        .ok_or(ApiError::BadRequest("userId is required".into()))?;
    store_configuration(&s, &auth, id, &config).await
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct PasswordChange {
    current_pw: Option<String>,
    new_pw: Option<String>,
    reset_password: bool,
}

async fn change_password(
    s: &AppState,
    auth: &Authed,
    id: JfId,
    b: PasswordChange,
) -> ApiResult<StatusCode> {
    self_or_admin(auth, id)?;
    let u = user(s, id).await?;
    if b.reset_password {
        if !auth.is_admin() {
            return Err(ApiError::Forbidden);
        }
        s.db.set_password_hash(id, None).await?;
        notify_updated(s, id).await;
        sign_out(s, auth, id).await?;
        user_event(s, jf_webhook::NotificationType::UserPasswordChanged, &u).await;
        return Ok(StatusCode::NO_CONTENT);
    }
    // Changing your own password needs the current one, even as an admin.
    if auth.user_id() == Some(id) && !verify_password(&u, b.current_pw.unwrap_or_default()).await? {
        return Err(ApiError::Forbidden);
    }
    let new = b.new_pw.unwrap_or_default();
    let hash = if new.is_empty() {
        None
    } else {
        Some(hash_password(new).await?)
    };
    s.db.set_password_hash(id, hash.as_deref()).await?;
    notify_updated(s, id).await;
    // Other devices must sign in with the new password.
    sign_out(s, auth, id).await?;
    user_event(s, jf_webhook::NotificationType::UserPasswordChanged, &u).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_password(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    Json(b): Json<PasswordChange>,
) -> ApiResult<StatusCode> {
    change_password(&s, &auth, id, b).await
}

async fn set_my_password(
    State(s): State<AppState>,
    auth: Authed,
    q: Q,
    Json(b): Json<PasswordChange>,
) -> ApiResult<StatusCode> {
    let id = q
        .id("UserId")?
        .or(auth.user_id())
        .ok_or(ApiError::BadRequest("userId is required".into()))?;
    change_password(&s, &auth, id, b).await
}
