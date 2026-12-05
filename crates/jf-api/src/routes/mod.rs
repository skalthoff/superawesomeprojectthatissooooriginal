pub(crate) mod admin;
mod audio;
mod backup;
mod branding;
mod collections;
mod dashboard;
mod hls;
mod home_rows;
pub(crate) mod images;
pub(crate) mod items;
mod library;
mod livetv;
mod localization;
pub(crate) mod logs;
pub(crate) mod lyrics;
mod media_segments;
pub(crate) mod music;
pub(crate) mod names;
mod playback;
pub(crate) mod playlists;
pub(crate) mod playstate;
pub(crate) mod quickconnect;

/// The named configuration that holds webhook settings, in the Webhook
/// plugin's shape.
pub(crate) const WEBHOOK_CONFIG: &str = "webhook";
mod recommend;
pub(crate) mod sessions;
mod shares;
mod socket;
mod startup;
mod streaming;
pub(crate) mod subtitles;
mod system;
mod trickplay;
mod usage_stats;
mod user_admin;
pub(crate) mod user_images;
pub(crate) mod users;
mod versions;

use axum::Router;
use axum::http::StatusCode;

use crate::state::AppState;

/// All API routes. Paths are lowercase; see the crate docs.
pub fn router() -> Router<AppState> {
    Router::new()
        .merge(system::router())
        .merge(startup::router())
        .merge(localization::router())
        .merge(users::router())
        .merge(user_admin::router())
        .merge(user_images::router())
        .merge(branding::router())
        .merge(items::router())
        .merge(home_rows::router())
        .merge(recommend::router())
        .merge(library::router())
        .merge(livetv::router())
        .merge(dashboard::router())
        .merge(playstate::router())
        .merge(sessions::router())
        .merge(images::router())
        .merge(playback::router())
        .merge(versions::router())
        .merge(hls::router())
        .merge(audio::router())
        .merge(subtitles::router())
        .merge(media_segments::router())
        .merge(trickplay::router())
        .merge(backup::router())
        .merge(socket::router())
        .merge(collections::router())
        .merge(names::router())
        .merge(music::router())
        .merge(lyrics::router())
        .merge(playlists::router())
        .merge(admin::router())
        .merge(logs::router())
        .merge(quickconnect::router())
        .merge(usage_stats::router())
        .merge(usage_stats::web_router())
        .merge(streaming::router())
        .merge(shares::router())
        // Marked so the behavior inventory (jf-compat) can tell "no such
        // route" from a handler's own 404.
        .fallback(|| async { (StatusCode::NOT_FOUND, [("x-jf-unrouted", "1")]) })
}
