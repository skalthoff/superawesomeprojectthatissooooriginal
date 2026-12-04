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
use crate::policy::Remote;
use crate::query::Q;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/users/authenticatebyname", post(authenticate_by_name))
        .route("/users/public", get(public_users))
        .route("/users/me", get(me))
        .route("/users/{id}/authenticate", post(authenticate_by_id))
        .route("/users/{id}/easypassword", post(easy_password))
        .route("/users/forgotpassword", post(forgot_password))
        .route("/users/forgotpassword/pin", post(forgot_password_pin))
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
    remote: Remote,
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
    password_sign_in(&state, &client, remote, ip, user, pw).await
}

/// The legacy `POST /Users/{id}/Authenticate?pw=`, kept for old clients.
async fn authenticate_by_id(
    State(state): State<AppState>,
    client: ClientInfo,
    remote: Remote,
    crate::network::ClientIp(ip): crate::network::ClientIp,
    Path(id): Path<JfId>,
    q: Q,
    body: Option<Json<Value>>,
) -> ApiResult<Json<Value>> {
    let user = state.db.user_by_id(id).await?.ok_or(ApiError::NotFound)?;
    let pw = q
        .str("Pw")
        .map(str::to_owned)
        .or_else(|| body.and_then(|Json(b)| b["Pw"].as_str().map(str::to_owned)))
        .unwrap_or_default();
    password_sign_in(&state, &client, remote, ip, user, pw).await
}

async fn password_sign_in(
    state: &AppState,
    client: &ClientInfo,
    Remote(remote): Remote,
    ip: Option<String>,
    user: User,
    pw: String,
) -> ApiResult<Json<Value>> {
    let (state, client) = (state.clone(), client.clone());
    if !verify_password(&user, pw.clone()).await? {
        crate::policy::failed_login(&state, &user).await?;
        auth_failed(&state, &client, &user.name, Some(user.id)).await;
        crate::activity::sign_in_failed(&state, &user.name, ip).await;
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
    if remote && !crate::policy::flag(&user, "EnableRemoteAccess") {
        return Err(ApiError::Forbidden);
    }
    crate::policy::successful_login(&state, &user).await?;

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
    crate::policy::check_sign_in(state, user, client.device_id.as_deref()).await?;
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

/// `GET /Users`, optionally only hidden or visible, disabled or enabled
/// accounts.
async fn all_users(State(state): State<AppState>, _: Admin, q: Q) -> ApiResult<Json<Vec<Value>>> {
    let s = state.settings().await;
    let hidden = q.bool("IsHidden");
    let disabled = q.bool("IsDisabled");
    Ok(Json(
        state
            .db
            .users()
            .await?
            .iter()
            .filter(|u| hidden.is_none_or(|h| crate::policy::flag(u, "IsHidden") == h))
            .filter(|u| disabled.is_none_or(|d| crate::policy::flag(u, "IsDisabled") == d))
            .map(|u| user_dto(u, &s))
            .collect(),
    ))
}

/// Easy (PIN) passwords were removed upstream in favour of Quick Connect;
/// 12.x refuses the call.
async fn easy_password(_: Authed) -> ApiResult<StatusCode> {
    Err(ApiError::Forbidden)
}

const RESET_FILE_PREFIX: &str = "passwordreset";

/// A pending password reset, in upstream's file format.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PasswordReset {
    expiration_date: String,
    pin: String,
    pin_file: String,
    user_name: String,
}

/// `POST /Users/ForgotPassword`: upstream's default reset provider. On the
/// local network, a PIN is written to a file in the server's data folder;
/// whoever can read that file can reset the password with it.
async fn forgot_password(
    State(state): State<AppState>,
    Remote(remote): Remote,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    use md5::{Digest, Md5};
    let entered = body["EnteredUsername"].as_str().unwrap_or_default().trim();
    let expires = chrono::Utc::now() + chrono::Duration::minutes(30);
    let hash = format!("{:x}", Md5::digest(entered.to_uppercase().as_bytes()));
    let file = state
        .config
        .data_dir
        .join(format!("{RESET_FILE_PREFIX}{hash}.json"));
    let pin_file = file.to_string_lossy().into_owned();
    let user = if entered.is_empty() {
        None
    } else {
        state.db.user_by_name(entered).await?
    };
    if let Some(user) = user.filter(|_| !remote) {
        let b = uuid::Uuid::new_v4().into_bytes();
        let pin = format!("{:02X}-{:02X}-{:02X}-{:02X}", b[0], b[1], b[2], b[3]);
        let reset = PasswordReset {
            expiration_date: crate::dto::jf_date(expires),
            pin,
            pin_file: pin_file.clone(),
            user_name: user.name.clone(),
        };
        let json = serde_json::to_vec(&reset).map_err(|e| ApiError::Internal(e.to_string()))?;
        tokio::fs::create_dir_all(&state.config.data_dir)
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        tokio::fs::write(&file, json)
            .await
            .map_err(|e| ApiError::Internal(format!("writing the reset PIN: {e}")))?;
        tracing::warn!(user = %user.name, file = %pin_file, "password reset requested; PIN written");
    } else if remote {
        tracing::warn!("password reset requested from outside the local network; ignored");
    }
    Ok(Json(json!({
        "Action": "PinCode",
        "PinFile": pin_file,
        "PinExpirationDate": crate::dto::jf_date(expires),
    })))
}

/// `POST /Users/ForgotPassword/Pin`: a matching, unexpired PIN becomes the
/// user's new password, as upstream.
async fn forgot_password_pin(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let entered = body["Pin"].as_str().unwrap_or_default().replace('-', "");
    let mut reset = Vec::new();
    let Ok(mut dir) = tokio::fs::read_dir(&state.config.data_dir).await else {
        return Err(ApiError::NotFound);
    };
    while let Ok(Some(entry)) = dir.next_entry().await {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(RESET_FILE_PREFIX) || !name.ends_with(".json") {
            continue;
        }
        let path = entry.path();
        let Some(r) = tokio::fs::read(&path)
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<PasswordReset>(&b).ok())
        else {
            continue;
        };
        let expired = chrono::DateTime::parse_from_rfc3339(&r.expiration_date)
            .map_or(true, |t| t < chrono::Utc::now());
        if expired {
            let _ = tokio::fs::remove_file(&path).await;
            continue;
        }
        if entered.is_empty() || r.pin.replace('-', "") != entered {
            continue;
        }
        let user = state
            .db
            .user_by_name(&r.user_name)
            .await?
            .ok_or(ApiError::NotFound)?;
        let hash = crate::auth::hash_password(r.pin.clone()).await?;
        state.db.set_password_hash(user.id, Some(&hash)).await?;
        // A forgotten password often follows a lockout.
        let mut policy = user.policy.clone();
        if policy.is_object() {
            policy["InvalidLoginAttemptCount"] = 0.into();
            state.db.set_user_policy(user.id, &policy).await?;
        }
        let _ = tokio::fs::remove_file(&path).await;
        tracing::warn!(user = %user.name, "password reset with a PIN");
        reset.push(user.name);
    }
    if reset.is_empty() {
        return Err(ApiError::NotFound);
    }
    Ok(Json(json!({ "Success": true, "UsersReset": reset })))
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
