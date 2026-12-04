//! Versions merged by hand: `POST /Videos/MergeVersions` and
//! `DELETE /Videos/{id}/AlternateSources` (upstream's VideosController).

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, post};
use jf_core::id::JfId;

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/videos/mergeversions", post(merge))
        .route("/videos/{id}/alternatesources", delete(split))
}

fn require_admin(auth: &Authed) -> ApiResult<()> {
    if auth.is_admin() {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

fn is_video(i: &jf_db::Item) -> bool {
    i.kind.media_type() == Some("Video")
}

/// `POST /Videos/MergeVersions?Ids=a,b,...`.
async fn merge(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<StatusCode> {
    require_admin(&auth)?;
    let mut items = Vec::new();
    for id in q.ids("Ids") {
        let item = s.db.item(id).await?.ok_or(ApiError::NotFound)?;
        if is_video(&item) {
            items.push(item);
        }
    }
    if items.len() < 2 {
        return Err(ApiError::BadRequest(
            "Please supply at least two videos to merge.".into(),
        ));
    }
    // As upstream: an item that already has versions stays the primary;
    // else plain video files before disc folders, then the widest picture.
    let mut primary = None;
    for i in &items {
        if i.primary_version_id.is_none() && !s.db.alternate_versions(i.id).await?.is_empty() {
            primary = Some(i.id);
            break;
        }
    }
    let primary = match primary {
        Some(p) => p,
        None => {
            let width = |i: &jf_db::Item| {
                crate::item_dto::media_info(i)
                    .and_then(|m| jf_transcode::decision::main_video(&m).and_then(|v| v.width))
                    .unwrap_or(0)
            };
            let not_file = |i: &jf_db::Item| {
                i.video_type
                    .as_deref()
                    .is_some_and(|t| !t.eq_ignore_ascii_case("VideoFile"))
            };
            let mut ranked: Vec<_> = items
                .iter()
                .map(|i| (not_file(i), -width(i), i.id))
                .collect();
            // Ties: upstream reads the items in database order, which is
            // by id.
            ranked.sort_by_key(|r| (r.0, r.1, r.2.to_n()));
            ranked[0].2
        }
    };
    let alts: Vec<JfId> = items
        .iter()
        .map(|i| i.id)
        .filter(|i| *i != primary)
        .collect();
    s.db.merge_versions(primary, &alts).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /Videos/{id}/AlternateSources`.
async fn split(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
) -> ApiResult<StatusCode> {
    require_admin(&auth)?;
    let item = s.db.item(id).await?.ok_or(ApiError::NotFound)?;
    if !is_video(&item) {
        return Err(ApiError::NotFound);
    }
    s.db.split_versions(item.primary_version_id.unwrap_or(item.id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
