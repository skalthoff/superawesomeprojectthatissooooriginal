//! `/Backup`: the dashboard's Backups page, as upstream's
//! `BackupController` (administrators only).

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::Value;

use crate::auth::Admin;
use crate::backup::{BackupError, Options};
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/backup", get(list))
        .route("/backup/create", post(create))
        .route("/backup/manifest", get(manifest))
        .route("/backup/restore", post(restore))
}

fn err(e: BackupError) -> ApiError {
    match e {
        BackupError::NotOurs(m) => ApiError::BadRequest(m),
        BackupError::Busy => ApiError::BadRequest(e.to_string()),
        e => ApiError::Internal(e.to_string()),
    }
}

async fn list(State(s): State<AppState>, _: Admin) -> Json<Value> {
    Json(Value::Array(s.backups.list().await))
}

async fn create(State(s): State<AppState>, _: Admin, body: Bytes) -> ApiResult<Json<Value>> {
    // The body may be empty or `null`: the defaults then.
    let opts: Options = serde_json::from_slice::<Option<Options>>(&body)
        .ok()
        .flatten()
        .unwrap_or_default();
    Ok(Json(
        s.backups.create(&s.db, opts, false).await.map_err(err)?,
    ))
}

async fn manifest(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<Response> {
    let path = q
        .str("path")
        .and_then(|p| s.backups.resolve(p))
        .ok_or_else(|| ApiError::BadRequest("path is required".into()))?;
    if !path.is_file() {
        return Err(ApiError::NotFound);
    }
    Ok(match s.backups.manifest(&path).await.map_err(err)? {
        Some(m) => Json(m).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

async fn restore(
    State(s): State<AppState>,
    _: Admin,
    Json(body): Json<Value>,
) -> ApiResult<StatusCode> {
    let path = body
        .get("ArchiveFileName")
        .and_then(Value::as_str)
        .and_then(|p| s.backups.resolve(p))
        .ok_or_else(|| ApiError::BadRequest("ArchiveFileName is required".into()))?;
    if !path.is_file() {
        return Err(ApiError::NotFound);
    }
    s.backups.schedule_restore(&path).await.map_err(err)?;
    // Answer first, then stop; the container's restart policy brings the
    // server back up, and the restore is applied before the database opens.
    let stop = s.shutdown.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        stop.notify_one();
        // Open websockets can hold a graceful stop; don't wait for them.
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        tracing::warn!("open connections didn't close; exiting for the restore");
        std::process::exit(0);
    });
    Ok(StatusCode::NO_CONTENT)
}
