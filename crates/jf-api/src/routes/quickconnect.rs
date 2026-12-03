//! Quick Connect: a TV shows a six-digit code, someone signed in on
//! another device approves it, and the TV is signed in without typing a
//! password.
//!
//! `POST /QuickConnect/Initiate` gives the TV a code and a secret; it polls
//! `GET /QuickConnect/Connect?secret=` until `POST /QuickConnect/Authorize`
//! approves the code, then signs in with `POST
//! /Users/AuthenticateWithQuickConnect`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::auth::{Authed, ClientInfo, new_token};
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::state::AppState;

/// How long a code stays usable, as upstream.
const LIFETIME: Duration = Duration::from_secs(10 * 60);

/// Codes waiting at once. Asking is open to anyone, so this bounds what a
/// flood of requests can hold.
const MAX_PENDING: usize = 64;

#[derive(Debug, Clone)]
struct Request {
    code: String,
    client: ClientInfo,
    created: Instant,
    added: chrono::DateTime<chrono::Utc>,
    /// The user who approved it.
    user: Option<JfId>,
}

/// Pending Quick Connect requests, by secret.
#[derive(Clone, Default)]
pub struct Requests(Arc<Mutex<HashMap<String, Request>>>);

impl Requests {
    async fn live(&self) -> tokio::sync::MutexGuard<'_, HashMap<String, Request>> {
        let mut m = self.0.lock().await;
        m.retain(|_, r| r.created.elapsed() < LIFETIME);
        m
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/quickconnect/enabled", get(enabled))
        .route("/quickconnect/initiate", post(initiate).get(initiate))
        .route("/quickconnect/connect", get(connect))
        .route("/quickconnect/authorize", post(authorize))
        .route("/users/authenticatewithquickconnect", post(authenticate))
}

async fn enabled() -> Json<bool> {
    Json(true)
}

fn result(secret: &str, r: &Request) -> Value {
    json!({
        "Authenticated": r.user.is_some(),
        "Secret": secret,
        "Code": r.code,
        "DeviceId": r.client.device_id.clone().unwrap_or_default(),
        "DeviceName": r.client.device.clone().unwrap_or_default(),
        "AppName": r.client.client.clone().unwrap_or_default(),
        "AppVersion": r.client.version.clone().unwrap_or_default(),
        "DateAdded": crate::dto::jf_date(r.added),
    })
}

async fn initiate(State(s): State<AppState>, client: ClientInfo) -> ApiResult<Json<Value>> {
    if client.device_id.is_none() {
        return Err(ApiError::BadRequest("a device id is required".into()));
    }
    let mut m = s.quick_connect.live().await;
    // A device asking again replaces its earlier code.
    let device = client.device_id.clone();
    m.retain(|_, r| r.user.is_some() || r.client.device_id != device);
    if m.len() >= MAX_PENDING {
        return Err(ApiError::TooManyRequests);
    }
    // Six digits, not already handed out.
    let code = loop {
        let n = uuid::Uuid::new_v4().as_u128() % 1_000_000;
        let c = format!("{n:06}");
        if !m.values().any(|r| r.code == c) {
            break c;
        }
    };
    let secret = format!("{}{}", new_token(), new_token());
    let r = Request {
        code,
        client,
        created: Instant::now(),
        added: chrono::Utc::now(),
        user: None,
    };
    let out = result(&secret, &r);
    m.insert(secret, r);
    Ok(Json(out))
}

async fn connect(State(s): State<AppState>, q: Q) -> ApiResult<Json<Value>> {
    let secret = q.str("Secret").unwrap_or_default();
    let m = s.quick_connect.live().await;
    let r = m.get(secret).ok_or(ApiError::NotFound)?;
    Ok(Json(result(secret, r)))
}

/// A signed-in user approves a code, for themselves or (as an admin) for
/// another user.
async fn authorize(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<bool>> {
    let me = auth.user_id().ok_or(ApiError::Forbidden)?;
    let user = q.id("UserId")?.unwrap_or(me);
    if user != me && !auth.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let code = q.str("Code").unwrap_or_default().trim().to_owned();
    let mut m = s.quick_connect.live().await;
    let r = m
        .values_mut()
        .find(|r| r.code == code && r.user.is_none())
        .ok_or(ApiError::NotFound)?;
    r.user = Some(user);
    tracing::info!(device = ?r.client.device, "quick connect approved");
    Ok(Json(true))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Body {
    secret: String,
}

async fn authenticate(
    State(s): State<AppState>,
    client: ClientInfo,
    Json(b): Json<Body>,
) -> ApiResult<Json<Value>> {
    // A secret signs in once.
    let r = {
        let mut m = s.quick_connect.live().await;
        match m.get(&b.secret) {
            Some(r) if r.user.is_some() => m.remove(&b.secret),
            _ => None,
        }
    }
    .ok_or(ApiError::Unauthorized)?;
    let user =
        s.db.user_by_id(r.user.ok_or(ApiError::Unauthorized)?)
            .await?
            .ok_or(ApiError::Unauthorized)?;
    if user.policy.get("IsDisabled").and_then(Value::as_bool) == Some(true) {
        return Err(ApiError::Forbidden);
    }
    // The device that asked, even if this call's headers differ.
    let client = ClientInfo {
        token: None,
        ..if client.device_id.is_some() {
            client
        } else {
            r.client
        }
    };
    Ok(Json(
        crate::routes::users::sign_in(&s, &user, &client).await?,
    ))
}
