//! Spotify and Tidal accounts: the "Streaming services" page where each
//! user links theirs, the sign-in callback, and the admin status.
//!
//! - `GET /streaming/accounts` the page (it signs in with the Jellyfin
//!   Web session in the same browser, or asks for a password)
//! - `GET /streaming/providers` each service: set up, linked, as whom
//! - `POST /streaming/{provider}/link` start linking: the sign-in URL
//! - `DELETE /streaming/{provider}/link` unlink
//! - `GET /streaming/callback/{provider}` where the service sends people
//!   back; finishes linking and returns to the page
//! - `POST /streaming/{provider}/sync` sync this user's likes now
//! - `GET /link/spotify/track/{id}` (any Spotify or Tidal path after
//!   `/link/{service}`, or `/link?url=`) the page that opens a shared
//!   link against the library; `GET /streaming/resolve?url=` its data
//! - `GET /streaming/status` admin: services, redirect URLs, linked users

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use jf_streaming::{Provider, StreamingError, relink_by};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{Admin, Authed};
use crate::error::{ApiError, ApiResult};
use crate::routes::system::local_address;
use crate::state::AppState;

const PAGE_HTML: &str = include_str!("../../web/streaming_accounts.html");
const LINK_HTML: &str = include_str!("../../web/streaming_link.html");

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/streaming/accounts", get(page))
        .route("/streaming/providers", get(providers))
        .route("/streaming/status", get(status))
        .route("/streaming/resolve", get(resolve))
        .route("/link", get(link_page))
        .route("/link/{*rest}", get(link_page))
        .route("/streaming/{provider}/link", post(link).delete(unlink))
        .route("/streaming/{provider}/sync", post(sync))
        .route("/streaming/callback/{provider}", get(callback))
}

fn provider(name: &str) -> ApiResult<Provider> {
    name.parse()
        .map_err(|()| ApiError::BadRequest(format!("unknown service {name}")))
}

pub(super) fn api_error(e: StreamingError) -> ApiError {
    match e {
        StreamingError::NotConfigured(_) | StreamingError::NotLinked(_) => ApiError::NotFound,
        StreamingError::BadState => ApiError::BadRequest(e.to_string()),
        StreamingError::RateLimited { .. } => ApiError::TooManyRequests,
        StreamingError::Relink(p) => {
            ApiError::BadRequest(format!("{} needs to be linked again", p.display_name()))
        }
        StreamingError::Db(d) => ApiError::Db(d),
        other => ApiError::Internal(other.to_string()),
    }
}

async fn page() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        PAGE_HTML,
    )
        .into_response()
}

async fn link_page() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        LINK_HTML,
    )
        .into_response()
}

#[derive(Deserialize)]
struct ResolveQuery {
    url: String,
}

/// What a Spotify or Tidal link is and where it is in the library.
async fn resolve(
    State(state): State<AppState>,
    Query(q): Query<ResolveQuery>,
    auth: Authed,
) -> ApiResult<Json<Value>> {
    let link = jf_streaming::resolve::parse_link(&q.url)
        .ok_or_else(|| ApiError::BadRequest("not a Spotify or Tidal link".into()))?;
    let index = state.streaming.library_index().await.map_err(api_error)?;
    let mut r = state
        .streaming
        .resolve(&link, auth.user_id(), &index)
        .await
        .map_err(api_error)?;
    // Only show library items this viewer may see.
    let v = crate::routes::items::viewer(&auth, None)?;
    if let Some(id) = r.item_id
        && crate::routes::items::visible_item(&state, &v, id)
            .await
            .is_err()
    {
        r.item_id = None;
    }
    for t in &mut r.tracks {
        if let Some(id) = t.item_id
            && crate::routes::items::visible_item(&state, &v, id)
                .await
                .is_err()
        {
            t.item_id = None;
        }
    }
    Ok(Json(serde_json::to_value(r).unwrap_or_default()))
}

async fn providers(State(state): State<AppState>, auth: Authed) -> ApiResult<Json<Value>> {
    let user = auth.user_id().ok_or(ApiError::Forbidden)?;
    let accounts = state.streaming.accounts(user).await.map_err(api_error)?;
    let list: Vec<Value> = Provider::ALL
        .iter()
        .map(|&p| {
            let a = accounts.iter().find(|a| a.provider == p.key());
            json!({
                "Id": p.key(),
                "Name": p.display_name(),
                "Configured": state.streaming.configured(p),
                "Linked": a.is_some(),
                "AccountName": a.and_then(|a| a.display_name.clone()),
                "LinkedAt": a.map(|a| a.linked_at),
                "RelinkBy": a.and_then(relink_by),
            })
        })
        .collect();
    Ok(Json(Value::Array(list)))
}

async fn link(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(name): Path<String>,
    auth: Authed,
) -> ApiResult<Json<Value>> {
    let p = provider(&name)?;
    let user = auth.user_id().ok_or(ApiError::Forbidden)?;
    let redirect = state
        .streaming
        .redirect_uri(p, &local_address(&state, &headers));
    let url = state
        .streaming
        .begin_link(user, p, &redirect)
        .await
        .map_err(api_error)?;
    Ok(Json(json!({ "Url": url })))
}

async fn unlink(
    State(state): State<AppState>,
    Path(name): Path<String>,
    auth: Authed,
) -> ApiResult<StatusCode> {
    let p = provider(&name)?;
    let user = auth.user_id().ok_or(ApiError::Forbidden)?;
    state.streaming.unlink(user, p).await.map_err(api_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sync the caller's likes with one service now.
async fn sync(
    State(state): State<AppState>,
    Path(name): Path<String>,
    auth: Authed,
) -> ApiResult<Json<Value>> {
    let p = provider(&name)?;
    let user = auth.user_id().ok_or(ApiError::Forbidden)?;
    let index = state.streaming.library_index().await.map_err(api_error)?;
    let report = state
        .streaming
        .sync_favourites(user, p, &index)
        .await
        .map_err(api_error)?;
    Ok(Json(serde_json::to_value(report).unwrap_or_default()))
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// Back from the service. Always lands on the page, with the outcome in
/// the query so it can say what happened.
async fn callback(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let back = |outcome: &str| Redirect::to(&format!("../accounts?{outcome}")).into_response();
    let Ok(p) = name.parse::<Provider>() else {
        return back("error=unknown");
    };
    if let Some(e) = q.error {
        tracing::info!(provider = %p, error = %e, "streaming sign-in declined");
        return back(&format!("error=declined&service={p}"));
    }
    let (Some(code), Some(st)) = (q.code, q.state) else {
        return back(&format!("error=incomplete&service={p}"));
    };
    match state.streaming.finish_link(p, &code, &st).await {
        Ok(_) => back(&format!("linked={p}")),
        Err(StreamingError::BadState) => back(&format!("error=expired&service={p}")),
        Err(e) => {
            tracing::warn!(provider = %p, error = %e, "streaming sign-in failed");
            back(&format!("error=failed&service={p}"))
        }
    }
}

async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    _admin: Admin,
) -> ApiResult<Json<Value>> {
    let origin = local_address(&state, &headers);
    let mut list = Vec::new();
    for p in Provider::ALL {
        let linked = state.db.streaming_accounts_for(p.key()).await?.len();
        list.push(json!({
            "Id": p.key(),
            "Name": p.display_name(),
            "Configured": state.streaming.configured(p),
            "RedirectUri": state.streaming.redirect_uri(p, &origin),
            "LinkedUsers": linked,
        }));
    }
    Ok(Json(json!({
        "PublicUrlSet": state.streaming.has_public_url(),
        "ShareUrl": state.streaming.share_url(),
        "AccountsPage": format!("{origin}/streaming/accounts"),
        "Providers": list,
    })))
}
