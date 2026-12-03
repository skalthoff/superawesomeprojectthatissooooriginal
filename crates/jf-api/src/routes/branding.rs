use axum::Json;
use axum::Router;
use axum::http::header;
use axum::routing::get;
use serde_json::json;

use crate::state::AppState;

pub fn router() -> Router<AppState> {
    let css = || async { ([(header::CONTENT_TYPE, "text/css")], "") };
    Router::new()
        .route(
            "/branding/configuration",
            get(|| async {
                Json(json!({
                    "LoginDisclaimer": null,
                    "CustomCss": null,
                    "SplashscreenEnabled": false,
                }))
            }),
        )
        .route("/branding/css", get(css))
        .route("/branding/css.css", get(css))
}
