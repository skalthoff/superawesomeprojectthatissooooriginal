use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_db::{NewSession, User};
use serde_json::{Value, json};

use crate::auth::{Admin, Authed, ClientInfo, new_token, verify_password};
use crate::dto::{AuthenticateUserByName, session_dto, user_dto};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/users/authenticatebyname", post(authenticate_by_name))
        .route("/users/public", get(public_users))
        .route("/users/me", get(me))
        .route("/users", get(all_users))
        .route(
            "/users/{id}",
            get(user_by_id)
                .post(crate::routes::user_admin::update_user)
                .delete(crate::routes::user_admin::delete_user),
        )
        .route("/sessions/logout", post(logout))
}

async fn authenticate_by_name(
    State(state): State<AppState>,
    client: ClientInfo,
    crate::network::ClientIp(ip): crate::network::ClientIp,
    Json(body): Json<AuthenticateUserByName>,
) -> ApiResult<Json<Value>> {
    let name = body.username.unwrap_or_default();
    let pw = body.pw.unwrap_or_default();
    let Some(user) = state.db.user_by_name(name.trim()).await? else {
        auth_failed(&state, &client, name.trim(), None).await;
        crate::activity::sign_in_failed(&state, name.trim(), ip).await;
        return Err(ApiError::Unauthorized);
    };
    if !verify_password(&user, pw.clone()).await? {
        auth_failed(&state, &client, name.trim(), Some(user.id)).await;
        crate::activity::sign_in_failed(&state, name.trim(), ip).await;
        return Err(ApiError::Unauthorized);
    }
    // An imported Jellyfin hash is replaced with Argon2 on first login.
    if user
        .password_hash
        .as_deref()
        .is_some_and(crate::auth::is_legacy_hash)
    {
        let hash = crate::auth::hash_password(pw).await?;
        state.db.set_password_hash(user.id, Some(&hash)).await?;
    }
    if user.policy.get("IsDisabled").and_then(Value::as_bool) == Some(true) {
        return Err(ApiError::Forbidden);
    }

    let result = sign_in(&state, &user, &client).await?;
    crate::activity::signed_in(&state, &user, ip).await;
    Ok(Json(result))
}

/// The "authentication failure" webhook.
async fn auth_failed(state: &AppState, client: &ClientInfo, name: &str, user: Option<JfId>) {
    use jf_webhook::{Data, NotificationType, escape};
    let mut d = Data::new(NotificationType::AuthenticationFailure);
    let app = client.client.clone().unwrap_or_default();
    d.set("App", app.clone());
    d.set("ClientName", app);
    d.set("Username", escape(name));
    d.set("NotificationUsername", escape(name));
    d.set("UserId", user.unwrap_or_else(JfId::nil));
    d.set("AppVersion", client.version.clone().unwrap_or_default());
    d.set("DeviceId", client.device_id.clone().unwrap_or_default());
    d.set("DeviceName", client.device.clone().unwrap_or_default());
    d.set("RemoteEndPoint", "");
    crate::events::emit(state, d).await;
}

/// Start a session for a user who proved who they are; the
/// `AuthenticationResult` clients expect.
pub(crate) async fn sign_in(
    state: &AppState,
    user: &User,
    client: &ClientInfo,
) -> ApiResult<Value> {
    let token = new_token();
    let session = state
        .db
        .create_session(
            &token,
            &NewSession {
                user_id: user.id,
                device_id: client.device_id.as_deref().unwrap_or("unknown"),
                device_name: client.device.as_deref().unwrap_or("Unknown device"),
                client: client.client.as_deref().unwrap_or("Unknown client"),
                app_version: client.version.as_deref().unwrap_or(""),
            },
        )
        .await?;
    state.db.record_login(user.id).await?;
    let user = state
        .db
        .user_by_id(user.id)
        .await?
        .ok_or(ApiError::Unauthorized)?;

    for kind in [
        jf_webhook::NotificationType::AuthenticationSuccess,
        jf_webhook::NotificationType::SessionStart,
    ] {
        let mut d = jf_webhook::Data::new(kind);
        crate::events::add_user(&mut d, &user);
        crate::events::add_session(&mut d, &user, &session);
        crate::events::emit(state, d).await;
    }

    let s = state.settings().await;
    tracing::info!(user = %user.name, client = %session.client, device = %session.device_name, "login");
    Ok(json!({
        "User": user_dto(&user, &s),
        "SessionInfo": session_dto(&session, &user, &s),
        "AccessToken": token,
        "ServerId": s.server_id,
    }))
}

/// Users shown on the login screen: those whose policy is not hidden.
async fn public_users(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    let s = state.settings().await;
    let users = state.db.users().await?;
    Ok(Json(
        users
            .iter()
            .filter(|u| {
                let hidden = u
                    .policy
                    .get("IsHidden")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let disabled = u
                    .policy
                    .get("IsDisabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                !hidden && !disabled
            })
            .map(|u| user_dto(u, &s))
            .collect(),
    ))
}

async fn me(State(state): State<AppState>, auth: Authed) -> ApiResult<Json<Value>> {
    let (user, _) = auth
        .user
        .ok_or(ApiError::BadRequest("API keys have no user".into()))?;
    Ok(Json(user_dto(&user, &state.settings().await)))
}

async fn all_users(State(state): State<AppState>, _: Admin) -> ApiResult<Json<Vec<Value>>> {
    let s = state.settings().await;
    Ok(Json(
        state
            .db
            .users()
            .await?
            .iter()
            .map(|u| user_dto(u, &s))
            .collect(),
    ))
}

async fn user_by_id(
    State(state): State<AppState>,
    auth: Authed,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id: JfId = id.parse().map_err(|_| ApiError::NotFound)?;
    if !auth.is_admin() && auth.user_id() != Some(id) {
        return Err(ApiError::Forbidden);
    }
    let user = state.db.user_by_id(id).await?.ok_or(ApiError::NotFound)?;
    Ok(Json(user_dto(&user, &state.settings().await)))
}

async fn logout(State(state): State<AppState>, auth: Authed) -> ApiResult<StatusCode> {
    if let Some((_, session)) = auth.user {
        state.db.delete_session(&session.token).await?;
        state
            .hub
            .close_session(&crate::hub::session_id(&session.token))
            .await;
    }
    Ok(StatusCode::NO_CONTENT)
}
