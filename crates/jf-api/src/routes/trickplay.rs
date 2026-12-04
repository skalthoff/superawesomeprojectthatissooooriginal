//! `/Videos/{id}/Trickplay/...`: seek-bar thumbnail tiles and their HLS
//! image playlist, as upstream's `TrickplayController`.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use jf_core::id::JfId;

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::routes::items::{viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/videos/{id}/trickplay/{width}/tiles.m3u8", get(playlist))
        .route("/videos/{id}/trickplay/{width}/{file}", get(tile))
}

/// The item the request is about: `MediaSourceId` (an alternate version)
/// when given, as upstream.
async fn source(s: &AppState, auth: &Authed, id: JfId, q: &Q) -> ApiResult<(JfId, Option<String>)> {
    let id = match q.str("MediaSourceId") {
        Some(m) => m.parse().map_err(|_| ApiError::NotFound)?,
        None => id,
    };
    let v = viewer(auth, None)?;
    let item = visible_item(s, &v, id).await?;
    Ok((id, item.path))
}

async fn playlist(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, width)): Path<(JfId, i64)>,
    q: Q,
) -> ApiResult<Response> {
    let (id, _) = source(&s, &auth, id, &q).await?;
    let info =
        s.db.trickplay_info(id, width)
            .await?
            .ok_or(ApiError::NotFound)?;
    let token = auth.client.token.clone().unwrap_or_default();
    let body = jf_trickplay::hls_playlist(&info, id, &token).ok_or(ApiError::NotFound)?;
    Ok((
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-mpegURL"),
        )],
        body,
    )
        .into_response())
}

async fn tile(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, width, file)): Path<(JfId, i64, String)>,
    q: Q,
) -> ApiResult<Response> {
    let index: u32 = file
        .strip_suffix(".jpg")
        .and_then(|n| n.parse().ok())
        .ok_or(ApiError::NotFound)?;
    let (id, media) = source(&s, &auth, id, &q).await?;
    let info =
        s.db.trickplay_info(id, width)
            .await?
            .ok_or(ApiError::NotFound)?;
    if i64::from(index) >= jf_trickplay::tile_count(&info) {
        return Err(ApiError::NotFound);
    }
    // In the data folder, or beside the media for a library that keeps
    // tiles there.
    let path = jf_trickplay::find_tile(
        &s.config.trickplay_dir(),
        id,
        media.as_deref(),
        &info,
        index,
    )
    .ok_or(ApiError::NotFound)?;
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::NotFound)?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/jpeg")),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment"),
            ),
            // Tiles of a file never change; a new file gets a new set
            // (and the old URL a different playlist).
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=3600"),
            ),
        ],
        bytes,
    )
        .into_response())
}
