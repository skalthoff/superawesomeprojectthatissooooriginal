mod branding;
mod localization;
mod startup;
mod system;
mod users;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;

use crate::state::AppState;

/// All API routes. Paths are lowercase; see the crate docs.
pub fn router() -> Router<AppState> {
    Router::new()
        .merge(system::router())
        .merge(startup::router())
        .merge(localization::router())
        .merge(users::router())
        .merge(branding::router())
        // Not implemented yet, but asked for by clients during setup and
        // login. Answer with "off" / "empty" rather than 404.
        .route("/quickconnect/enabled", get(|| async { axum::Json(false) }))
        .route(
            "/library/virtualfolders",
            get(|_: crate::auth::SetupOrAdmin| async { axum::Json(Vec::<()>::new()) }),
        )
        .fallback(|| async { StatusCode::NOT_FOUND })
}
