mod admin;
mod audio;
mod branding;
mod collections;
mod hls;
mod images;
pub(crate) mod items;
mod library;
mod localization;
mod lyrics;
mod media_segments;
pub(crate) mod music;
mod names;
mod playback;
pub(crate) mod playlists;
pub(crate) mod playstate;
mod recommend;
pub(crate) mod sessions;
mod socket;
mod startup;
pub(crate) mod subtitles;
mod system;
mod user_admin;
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
        .merge(user_admin::router())
        .merge(branding::router())
        .merge(items::router())
        .merge(recommend::router())
        .merge(library::router())
        .merge(playstate::router())
        .merge(sessions::router())
        .merge(images::router())
        .merge(playback::router())
        .merge(hls::router())
        .merge(audio::router())
        .merge(subtitles::router())
        .merge(media_segments::router())
        .merge(socket::router())
        .merge(collections::router())
        .merge(names::router())
        .merge(music::router())
        .merge(lyrics::router())
        .merge(playlists::router())
        .merge(admin::router())
        // Not implemented yet, but asked for by clients during setup and
        // login. Answer with "off" / "empty" rather than 404.
        .route("/quickconnect/enabled", get(|| async { axum::Json(false) }))
        .fallback(|| async { StatusCode::NOT_FOUND })
}
