//! `/Collections`: create collections and change what is in them.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::routes::items::{Viewer, viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/collections", post(create))
        .route("/collections/{id}/items", post(add).delete(remove))
}

/// Admins, and users whose policy allows managing collections.
fn may_manage(auth: &Authed) -> ApiResult<()> {
    let allowed = auth.is_admin()
        || auth.user.as_ref().is_some_and(|(u, _)| {
            u.policy
                .get("EnableCollectionManagement")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });
    if allowed {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

/// The items named in `Ids` that the caller can see.
async fn visible_ids(s: &AppState, v: &Viewer, q: &Q) -> ApiResult<Vec<JfId>> {
    let mut out = Vec::new();
    for id in q.ids("Ids") {
        visible_item(s, v, id).await?;
        out.push(id);
    }
    Ok(out)
}

async fn collection(s: &AppState, v: &Viewer, id: JfId) -> ApiResult<JfId> {
    let item = visible_item(s, v, id).await?;
    if item.kind == ItemKind::BoxSet {
        Ok(item.id)
    } else {
        Err(ApiError::NotFound)
    }
}

async fn create(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    may_manage(&auth)?;
    let v = viewer(&auth, None)?;
    let name = q
        .str("Name")
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| ApiError::BadRequest("Name is required".into()))?;
    let ids = visible_ids(&s, &v, &q).await?;
    let id = s.db.create_collection(None, name).await?;
    if !ids.is_empty() {
        s.db.add_to_collection(id, &ids).await?;
    }
    Ok(Json(json!({ "Id": id })))
}

async fn add(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<StatusCode> {
    may_manage(&auth)?;
    let v = viewer(&auth, None)?;
    let c = collection(&s, &v, id).await?;
    let ids = visible_ids(&s, &v, &q).await?;
    s.db.add_to_collection(c, &ids).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<StatusCode> {
    may_manage(&auth)?;
    let v = viewer(&auth, None)?;
    let c = collection(&s, &v, id).await?;
    // Removing doesn't need the members to be visible; a member whose
    // library is gone should still be removable.
    s.db.remove_from_collection(c, &q.ids("Ids")).await?;
    Ok(StatusCode::NO_CONTENT)
}
