use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::auth::{Admin, Authed};
use crate::dto::PublicSystemInfo;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/system/info/public", get(public_info))
        .route("/system/info", get(info))
        .route("/system/ping", get(ping).post(ping))
        .route("/system/endpoint", get(endpoint))
        .route("/playback/bitratetest", get(bitrate_test))
        .route("/health", get(health))
        .route("/system/restart", post(restart))
        .route("/system/shutdown", post(shutdown))
}

/// `POST /System/Restart`: stop, then start again in place.
async fn restart(State(state): State<AppState>, _: Admin) -> StatusCode {
    crate::lifecycle::stop_server(&state, true).await;
    StatusCode::NO_CONTENT
}

/// `POST /System/Shutdown`. Under Docker, the container's restart policy
/// decides whether it comes back (as with Jellyfin's own image).
async fn shutdown(State(state): State<AppState>, _: Admin) -> StatusCode {
    crate::lifecycle::stop_server(&state, false).await;
    StatusCode::NO_CONTENT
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

/// `GET /System/Endpoint`: is the caller on the local network? Jellyfin
/// Web asks this before changing playback quality, and keeps separate
/// quality settings for home and away.
async fn endpoint(
    State(state): State<AppState>,
    _auth: Authed,
    parts: axum::http::request::Parts,
) -> Json<Value> {
    let ip = parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| crate::network::client_ip(c.0.ip(), &parts.headers, &state.config.known_proxies));
    // No connection info means an in-process call (tests): local.
    let in_network = ip.is_none_or(crate::network::is_local);
    let is_local = ip.is_none_or(|ip| ip.is_loopback());
    Json(json!({ "IsLocal": is_local, "IsInNetwork": in_network }))
}

/// `GET /Playback/BitrateTest?Size=n`: `n` bytes that don't compress, for
/// the clients' speed test (Jellyfin Web's "Auto" quality).
async fn bitrate_test(_auth: Authed, q: crate::query::Q) -> axum::response::Response {
    const MAX: u64 = 100 * 1024 * 1024;
    const CHUNK: u64 = 64 * 1024;
    let size = q.int::<u64>("Size").unwrap_or(102_400).min(MAX);
    use futures_util::StreamExt;
    // xorshift: cheap bytes that no proxy can compress.
    let chunks = futures_util::stream::unfold(
        (size, 0x9E37_79B9_7F4A_7C15u64),
        |(left, mut x)| async move {
            if left == 0 {
                return None;
            }
            let n = left.min(CHUNK) as usize;
            let mut buf = Vec::with_capacity(n + 8);
            while buf.len() < n {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                buf.extend_from_slice(&x.to_le_bytes());
            }
            buf.truncate(n);
            Some((Ok::<_, std::io::Error>(buf), (left - n as u64, x)))
        },
    )
    // The compression layer can poll a body again after it ended; an
    // unfused `unfold` panics when it is.
    .fuse();
    let mut resp = axum::response::Response::new(axum::body::Body::from_stream(chunks));
    let h = resp.headers_mut();
    h.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(
        axum::http::header::CONTENT_LENGTH,
        axum::http::HeaderValue::from(size),
    );
    h.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    // Random bytes don't compress; don't spend the CPU trying.
    h.insert(
        axum::http::header::CONTENT_ENCODING,
        axum::http::HeaderValue::from_static("identity"),
    );
    resp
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
            "IsShuttingDown": state.lifecycle.is_stopping(),
            "SupportsLibraryMonitor": true,
            "WebSocketPortNumber": state.config.bind.port(),
            "CompletedInstallations": [],
            "CanSelfRestart": true,
            "CanLaunchWebBrowser": false,
            "ProgramDataPath": state.config.data_dir,
            "WebPath": state.config.web_dir,
            "ItemsByNamePath": state.config.data_dir.join("metadata"),
            "CachePath": state.config.cache_dir,
            "LogPath": state.config.log_dir(),
            "InternalMetadataPath": state.config.data_dir.join("metadata"),
            "TranscodingTempPath": state.config.cache_dir.join("transcode"),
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
