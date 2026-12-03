//! `GET /MediaSegments/{itemId}`: intros, credits, recaps and previews,
//! which clients use for their "Skip intro" buttons.

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_segments::SegmentKind;
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::ApiResult;
use crate::query::Q;
use crate::routes::items::{viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/mediasegments/{id}", get(segments))
}

async fn segments(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, None)?;
    let item = visible_item(&s, &v, id).await?;
    let wanted: Vec<SegmentKind> = q
        .list("IncludeSegmentTypes")
        .iter()
        .filter_map(|t| SegmentKind::parse(t))
        .collect();
    let items: Vec<Value> =
        s.db.media_segments(item.id)
            .await?
            .into_iter()
            .filter_map(|(sid, kind, start, end)| {
                let k = SegmentKind::parse(&kind).unwrap_or(SegmentKind::Unknown);
                (wanted.is_empty() || wanted.contains(&k)).then(|| {
                    json!({
                        "Id": sid,
                        "ItemId": item.id,
                        "Type": k.as_str(),
                        "StartTicks": start,
                        "EndTicks": end,
                    })
                })
            })
            .collect();
    Ok(Json(json!({
        "Items": items,
        "TotalRecordCount": items.len(),
        "StartIndex": 0,
    })))
}
