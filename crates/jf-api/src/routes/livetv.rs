//! Live TV and plugin channels. jellyfin-rs has neither, but clients still
//! ask: Jellyfin Web's home page asks for the "On Now" row before it draws
//! any other row, and a 404 there left the home page with only "My Media".
//! The user editor in the dashboard asks for channels the same way. Answer
//! with empty lists, as Jellyfin does with no tuner set up.

use axum::Json;
use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    let mut r = Router::new()
        .route("/livetv/info", get(info))
        .route("/livetv/guideinfo", get(guide_info))
        .route("/livetv/tunerhosts/types", get(empty_list))
        .route("/livetv/recordings/folders", get(empty))
        .route("/livetv/programs", get(empty).post(empty))
        .route("/livestreams/open", post(open_stream))
        .route("/livestreams/close", post(close_stream));
    for path in [
        "/livetv/programs/recommended",
        "/livetv/channels",
        "/livetv/recordings",
        "/livetv/recordings/series",
        "/livetv/recordings/groups",
        "/livetv/timers",
        "/livetv/seriestimers",
        "/channels",
        "/channels/features",
    ] {
        r = match path {
            "/channels/features" => r.route(path, get(empty_list)),
            _ => r.route(path, get(empty)),
        };
    }
    r
}

async fn empty(_auth: Authed) -> Json<Value> {
    Json(json!({ "Items": [], "TotalRecordCount": 0, "StartIndex": 0 }))
}

async fn empty_list(_auth: Authed) -> Json<Value> {
    Json(json!([]))
}

async fn info(_auth: Authed) -> Json<Value> {
    Json(json!({ "Services": [], "IsEnabled": false, "EnabledUsers": [] }))
}

async fn guide_info(_auth: Authed) -> Json<Value> {
    let now = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.7fZ")
        .to_string();
    Json(json!({ "StartDate": now, "EndDate": now }))
}

/// `POST /LiveStreams/Open`: only tuners and remote sources need opening
/// (`RequiresOpening`), and there are none, so this fails as Jellyfin's
/// does without a tuner.
async fn open_stream(_auth: Authed) -> ApiResult<StatusCode> {
    Err(ApiError::BadRequest("Error processing request.".into()))
}

/// `POST /LiveStreams/Close`: nothing is ever open; succeeds as upstream.
async fn close_stream(_auth: Authed) -> StatusCode {
    StatusCode::NO_CONTENT
}
