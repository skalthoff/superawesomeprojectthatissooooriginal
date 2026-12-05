//! The "Refresh personal music mixes" scheduled task: My Mix n, Daily
//! Discovery and New Arrivals playlists for every music listener.
//!
//! Off until `EnablePersonalMixes: true` is set in the server
//! configuration; the task then runs daily (05:00 by default).

use chrono::{Datelike, Local};
use serde_json::Value;

use crate::routes::items::policy_libraries;
use crate::state::AppState;
use crate::tasks::Ctx;

/// The server configuration switch.
pub(crate) const SETTING: &str = "EnablePersonalMixes";

pub(crate) async fn enabled(state: &AppState) -> bool {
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
        tracing::info!("personal mixes are off ({SETTING} is false)");
        return Ok(());
    }
    // Take in yesterday's listening first.
    s.recommender.refresh().await.map_err(|e| e.to_string())?;
    ctx.report_progress(30.0);
    let model = s.recommender.model().await.map_err(|e| e.to_string())?;
    let mut listeners = Vec::new();
    for user in model.music_listeners() {
        let Some(u) = s.db.user_by_id(user).await.map_err(|e| e.to_string())? else {
            continue;
        };
        if u.policy.get("IsDisabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        listeners.push(jf_service::Listener {
            user,
            libraries: policy_libraries(&u.policy),
        });
    }
    let day = u64::try_from(Local::now().date_naive().num_days_from_ce()).unwrap_or(0);
    let report = jf_service::refresh_personal_mixes(
        &s.db,
        &model,
        &listeners,
        &jf_recommend::PersonalMixOptions::default(),
        day,
    )
    .await
    .map_err(|e| e.to_string())?;
    tracing::info!(
        users = report.users,
        created = report.created,
        updated = report.updated,
        dismissed = report.dismissed,
        emptied = report.emptied,
        "personal mixes refreshed"
    );
    Ok(())
}
