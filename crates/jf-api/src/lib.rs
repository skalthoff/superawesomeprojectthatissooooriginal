#![recursion_limit = "256"]

//! Jellyfin-compatible HTTP API.
//!
//! Paths, query names and JSON shapes follow upstream Jellyfin so existing
//! clients work unchanged. Routing is case-insensitive like ASP.NET: request
//! paths are lowercased before matching, and every route is registered in
//! lowercase.

mod activity;
mod audio_analysis;
mod auth;
mod background;
pub mod backup;
mod downloads;
mod dto;
mod error;
mod events;
mod housekeeping;
mod hub;
mod image_effects;
mod item_dto;
mod library_images;
mod library_jobs;
pub mod lifecycle;
mod listenbrainz;
mod live;
mod lyrics_dump;
mod network;
mod personal_mixes;
mod policy;
mod query;
mod routes;
mod state;
mod stream_select;
mod streaming_sync;
pub mod tasks;

use std::path::Path;

use axum::Router;
use axum::extract::Request;
use axum::http::Uri;
use axum::response::Redirect;
use axum::routing::get;
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::trace::TraceLayer;

pub use error::ApiError;
pub use state::AppState;

/// Build the full application: API routes, optional web client, middleware.
///
/// Pass the result to [`service`] before serving.
pub fn app(state: AppState) -> Router {
    let api = routes::router()
        // A JSON body that doesn't fit is axum's 422; ASP.NET's model
        // binding (and so every Jellyfin client) expects 400.
        .layer(axum::middleware::map_response(
            |mut r: axum::response::Response| async move {
                if r.status() == axum::http::StatusCode::UNPROCESSABLE_ENTITY {
                    *r.status_mut() = axum::http::StatusCode::BAD_REQUEST;
                }
                r
            },
        ))
        .layer(CompressionLayer::new().compress_when(compressible()))
        .layer(CorsLayer::permissive())
        .with_state(state.clone());

    let mut inner = Router::new().merge(api);
    if let Some(dir) = state.config.web_dir.as_deref() {
        inner = inner.merge(web_router(dir));
    }
    inner = inner
        .route("/", get(|| async { Redirect::temporary("web/") }))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            network::enforce_remote_access,
        ))
        .layer(TraceLayer::new_for_http());

    let base = state.config.base_url.clone();
    if base.is_empty() {
        inner
    } else {
        Router::new().nest(&base, inner)
    }
}

/// Compress text responses only (JSON, XML, playlists, subtitles). Media,
/// images and the bitrate test's random bytes never shrink, and compressing
/// a streamed body broke the bitrate test and live audio transcodes mid-way
/// (the encoder polled the finished stream again and the task panicked).
fn compressible() -> impl tower_http::compression::Predicate {
    use tower_http::compression::Predicate;
    use tower_http::compression::predicate::SizeAbove;
    SizeAbove::new(256).and(
        |_: axum::http::StatusCode,
         _: axum::http::Version,
         h: &axum::http::HeaderMap,
         _: &axum::http::Extensions| {
            let ct = h
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            ct.starts_with("text/")
                || ct.contains("json")
                || ct.contains("xml")
                || ct.contains("mpegurl")
                || ct.contains("javascript")
        },
    )
}

/// Serve a jellyfin-web build at `/web`, falling back to `index.html`.
fn web_router(dir: &Path) -> Router {
    let index = dir.join("index.html");
    let serve = ServeDir::new(dir)
        .precompressed_br()
        .precompressed_gzip()
        .fallback(ServeFile::new(index));
    Router::new()
        .route("/web", get(|| async { Redirect::permanent("web/") }))
        .nest_service("/web/", serve)
}

/// The service to serve: `app` wrapped so request paths are lowercased
/// before routing (see the crate docs).
pub type Service = tower::util::MapRequest<Router, fn(Request) -> Request>;

/// Wrap a router so API paths match case-insensitively.
pub fn service(router: Router) -> Service {
    tower::ServiceExt::map_request(router, lowercase_request as fn(Request) -> Request)
}

fn lowercase_request(mut req: Request) -> Request {
    let uri = req.uri();
    let path = uri.path();
    if is_static_path(path) || !path.bytes().any(|b| b.is_ascii_uppercase()) {
        return req;
    }
    let mut new = path.to_ascii_lowercase();
    if let Some(q) = uri.query() {
        new.push('?');
        new.push_str(q);
    }
    if let Ok(pq) = new.parse() {
        let mut parts = uri.clone().into_parts();
        parts.path_and_query = Some(pq);
        if let Ok(u) = Uri::from_parts(parts) {
            *req.uri_mut() = u;
        }
    }
    req
}

fn is_static_path(path: &str) -> bool {
    // Matches `/web/...` with or without a base URL in front.
    path.split('/').any(|seg| seg == "web")
}
