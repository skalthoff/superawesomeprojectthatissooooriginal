use axum::routing::get;
use axum::{Json, Router};
use jf_core::localization;

use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/localization/cultures",
            get(|| async { Json(localization::cultures()) }),
        )
        .route(
            "/localization/countries",
            get(|| async { Json(localization::countries()) }),
        )
        .route(
            "/localization/options",
            get(|| async { Json(localization::options()) }),
        )
        .route(
            "/localization/parentalratings",
            get(|| async { Json(super::dashboard::parental_ratings()) }),
        )
}
