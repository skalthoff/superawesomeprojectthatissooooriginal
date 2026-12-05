//! The "Refresh ListenBrainz music data" scheduled task: similar artists
//! and worldwide listening for the library's artists and recordings, by
//! their MusicBrainz ids, for music recommendations.
//!
//! Off until `EnableListenBrainz: true` is set in the server
//! configuration. Sends ListenBrainz only MusicBrainz ids from tags, never
//! anything about who listens to what here. Runs nightly; each id is asked
//! about again every two weeks, the most played artists first.

use serde_json::Value;

use crate::state::AppState;
use crate::tasks::Ctx;

/// The server configuration switch.
pub(crate) const SETTING: &str = "EnableListenBrainz";
/// Similar-artist requests per night (one artist each, under a second
/// apart): about 20 minutes; a 5,700-artist library fills in four nights.
const SIMILAR_PER_RUN: usize = 1500;

async fn enabled(state: &AppState) -> bool {
    state
        .db
        .config_document("server")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.get(SETTING).and_then(Value::as_bool))
        .unwrap_or(false)
}

pub(crate) async fn run(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    if !enabled(s).await {
        tracing::info!("ListenBrainz refresh is off ({SETTING} is false)");
        return Ok(());
    }
    let m = &s.config.metadata;
    let http = jf_providers::http::Http::new().map_err(|e| e.to_string())?;
    let lb = jf_providers::listenbrainz::ListenBrainz::new(http)
        .with_bases(
            m.listenbrainz_url.as_deref(),
            m.listenbrainz_labs_url.as_deref(),
        )
        .with_algorithm(m.listenbrainz_algorithm.as_deref());
    let report = jf_service::refresh_listenbrainz(&s.db, &lb, SIMILAR_PER_RUN, || ctx.cancelled())
        .await
        .map_err(|e| e.to_string())?;
    tracing::info!(
        similar = report.similar,
        artists = report.artists,
        recordings = report.recordings,
        failed = report.failed,
        left = report.left,
        "ListenBrainz data refreshed"
    );
    if report.failed > 0 && report.similar + report.artists + report.recordings == 0 {
        return Err(format!(
            "ListenBrainz didn't answer ({} requests failed)",
            report.failed
        ));
    }
    // Take the new data into recommendations now rather than at the next
    // hourly rebuild, so 5 AM mixes use it.
    s.recommender.refresh().await.map_err(|e| e.to_string())?;
    Ok(())
}
