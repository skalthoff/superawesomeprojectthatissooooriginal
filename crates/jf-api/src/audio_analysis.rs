//! The "Analyze how music sounds" scheduled task: an audio embedding for
//! every track (see `jf-embed`), computed on the Arc GPU while nobody is
//! playing anything, for recommendations to find music that sounds alike.
//!
//! Off until `EnableAudioAnalysis: true` is set in the server
//! configuration. `AudioAnalysisDevice` picks the OpenVINO device (`GPU`
//! by default, falling back to `CPU`). The model is downloaded into
//! `<data>/models` on first use. Needs the OpenVINO runtime (2025.1 or
//! later) in the image; without it the task ends with that error.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jf_embed::{Embedder, OpenVinoEmbedder};
use serde_json::Value;

use crate::state::AppState;
use crate::tasks::Ctx;

pub(crate) const SETTING: &str = "EnableAudioAnalysis";
pub(crate) const DEVICE_SETTING: &str = "AudioAnalysisDevice";
const PAGE: i64 = 200;

async fn setting(state: &AppState, key: &str) -> Option<Value> {
    state
        .db
        .config_document("server")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.get(key).cloned())
}

pub(crate) async fn run(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    if setting(s, SETTING).await.and_then(|v| v.as_bool()) != Some(true) {
        tracing::info!("audio analysis is off ({SETTING} is false)");
        return Ok(());
    }
    let device = setting(s, DEVICE_SETTING)
        .await
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "GPU".into());
    let (model_path, labels) = jf_embed::ensure_model(&s.config.data_dir.join("models"))
        .await
        .map_err(|e| e.to_string())?;
    let embedder =
        tokio::task::spawn_blocking(move || OpenVinoEmbedder::load(&model_path, &device))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
    let model_name = embedder.describe();
    tracing::info!(model = %model_name, "audio analysis started");
    let embedder = Arc::new(Mutex::new(embedder));
    let frontend = jf_embed::frontend::Frontend::new();

    let (mut done, total) = s.db.embedding_coverage().await.map_err(|e| e.to_string())?;
    let (mut analysed, mut failed, mut agree, mut checked) = (0u64, 0u64, 0u64, 0u64);
    let started = std::time::Instant::now();
    let mut after = None;
    'pages: loop {
        let page =
            s.db.tracks_needing_embedding(after, PAGE)
                .await
                .map_err(|e| e.to_string())?;
        let Some(last) = page.last() else {
            break;
        };
        after = Some(last.id);
        for t in page {
            // Playback comes first: wait while anyone is listening or
            // watching.
            while s.sessions.anyone_playing().await {
                if ctx.cancelled() {
                    break 'pages;
                }
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            if ctx.cancelled() {
                break 'pages;
            }
            let secs = t.run_time_ticks.map(|r| r as f64 / 10_000_000.0);
            let patches = match jf_embed::track_patches(
                &s.config.ffmpeg,
                Path::new(&t.path),
                secs,
                &frontend,
            )
            .await
            {
                Ok(p) => p,
                Err(e) => {
                    tracing::debug!(path = %t.path, error = %e, "track not analysed");
                    s.db.set_item_vector(t.id, "embedding", None, "failed")
                        .await
                        .map_err(|e| e.to_string())?;
                    failed += 1;
                    continue;
                }
            };
            let e = embedder.clone();
            let out = tokio::task::spawn_blocking(move || {
                e.lock()
                    .map_err(|e| e.to_string())?
                    .embed(&patches)
                    .map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())??;
            s.db.set_item_vector(t.id, "embedding", Some(&out.embedding), &model_name)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(styles) = &out.styles {
                s.db.set_item_vector(t.id, "styles", Some(styles), &model_name)
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(ok) = jf_embed::style_agrees(styles, &labels, &t.genres) {
                    checked += 1;
                    agree += u64::from(ok);
                }
            }
            analysed += 1;
            done += 1;
            if total > 0 {
                ctx.report_progress(done as f64 * 100.0 / total as f64);
            }
        }
    }
    let per_track = started.elapsed().as_secs_f64() / (analysed.max(1)) as f64;
    // The model guesses one of 400 Discogs styles; if the input features
    // were computed wrong, its guesses stop matching the files' tags.
    let agreement = (checked > 0).then(|| (agree * 100 / checked) as i64);
    tracing::info!(
        analysed,
        failed,
        coverage = format!("{done}/{total}"),
        seconds_per_track = format!("{per_track:.2}"),
        style_agreement_pct = agreement,
        "audio analysis finished"
    );
    if checked >= 50 && agreement.is_some_and(|a| a < 15) {
        return Err(format!(
            "the model's styles match only {}% of {checked} tagged tracks; the audio features may be wrong",
            agreement.unwrap_or(0)
        ));
    }
    Ok(())
}
