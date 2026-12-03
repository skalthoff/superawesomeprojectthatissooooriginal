use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::dto::PublicSystemInfo;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/system/info/public", get(public_info))
        .route("/system/info", get(info))
        .route("/system/ping", get(ping).post(ping))
        .route("/health", get(health))
}

/// Liveness check, as upstream Jellyfin's `/health`: plain-text `Healthy`
/// when the database answers, 503 `Unhealthy` otherwise. No auth, so
/// Docker, reverse proxies and uptime monitors can poll it.
async fn health(State(state): State<AppState>) -> (StatusCode, &'static str) {
    match state.db.ping().await {
        Ok(()) => (StatusCode::OK, "Healthy"),
        Err(e) => {
            tracing::warn!(error = %e, "health check: database unavailable");
            (StatusCode::SERVICE_UNAVAILABLE, "Unhealthy")
        }
    }
}

/// Best guess at the address clients reached us on.
pub fn local_address(state: &AppState, headers: &HeaderMap) -> String {
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get("host"))
        .and_then(|h| h.to_str().ok())
        .map_or_else(|| state.config.bind.to_string(), str::to_owned);
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("http");
    format!("{scheme}://{host}{}", state.config.base_url)
}

async fn public_info(State(state): State<AppState>, headers: HeaderMap) -> Json<PublicSystemInfo> {
    let s = state.settings().await;
    Json(PublicSystemInfo::new(&s, local_address(&state, &headers)))
}

async fn info(State(state): State<AppState>, headers: HeaderMap, _auth: Authed) -> Json<Value> {
    let s = state.settings().await;
    let mut v = serde_json::to_value(PublicSystemInfo::new(&s, local_address(&state, &headers)))
        .unwrap_or_default();
    if let Some(obj) = v.as_object_mut() {
        let extra = json!({
            "OperatingSystemDisplayName": std::env::consts::OS,
            "PackageName": "jellyfin-rs",
            "HasPendingRestart": false,
            "IsShuttingDown": false,
            "SupportsLibraryMonitor": true,
            "WebSocketPortNumber": state.config.bind.port(),
            "CompletedInstallations": [],
            "CanSelfRestart": false,
            "CanLaunchWebBrowser": false,
            "ProgramDataPath": state.config.data_dir,
            "WebPath": state.config.web_dir,
            "ItemsByNamePath": state.config.data_dir.join("metadata"),
            "CachePath": state.config.cache_dir,
            "LogPath": state.config.data_dir.join("log"),
            "InternalMetadataPath": state.config.data_dir.join("metadata"),
            "TranscodingTempPath": state.config.cache_dir.join("transcodes"),
            "CastReceiverApplications": [],
            "HasUpdateAvailable": false,
            "EncoderLocation": "System",
            "SystemArchitecture": std::env::consts::ARCH,
        });
        if let Some(e) = extra.as_object() {
            obj.extend(e.clone());
        }
    }
    Json(v)
}

async fn ping(State(state): State<AppState>) -> Json<String> {
    Json(state.settings().await.server_name)
}
