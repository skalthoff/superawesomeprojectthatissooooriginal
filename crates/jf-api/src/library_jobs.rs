//! The library scheduled tasks that fill in what scans leave out: media
//! segments, lyrics, subtitles and loudness. Each honours its library's
//! `LibraryOptions` the way Jellyfin 12.4 does.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use jf_core::id::JfId;
use jf_core::media::MediaStream;
use jf_db::{LibraryRecord, NewActivity};
use serde_json::{Value, json};

use crate::state::AppState;
use crate::tasks::Ctx;

const PAGE: i64 = 200;

/// A boolean `LibraryOptions` key, or `default` when the library's options
/// don't set it.
fn library_flag(lib: &LibraryRecord, key: &str, default: bool) -> bool {
    lib.options
        .get(key)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

/// Whether a library's options name `provider` in a `Disabled*` list.
fn provider_disabled(lib: &LibraryRecord, list: &str, provider: &str) -> bool {
    lib.options
        .get(list)
        .and_then(Value::as_array)
        .is_some_and(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .any(|p| p.eq_ignore_ascii_case(provider))
        })
}

fn string_list(v: Option<&Value>) -> Option<Vec<String>> {
    v.and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

/// Spread a library's share of the run over its own progress.
fn library_progress(ctx: &Ctx, index: usize, count: usize, within: f64) {
    #[allow(clippy::cast_precision_loss)]
    let pct = (index as f64 + within.clamp(0.0, 1.0)) / count.max(1) as f64 * 100.0;
    ctx.report_progress(pct);
}

// ---- Media Segment Scan -------------------------------------------------

/// "Media Segment Scan": intro and credits detection over every season
/// that needs it, as after a library scan.
pub async fn run_segment_scan(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    if !s.config.detect_segments {
        tracing::info!("segment detection is turned off in the config; nothing to do");
        return Ok(());
    }
    let detector =
        jf_segments::detector::Detector::new(s.db.clone(), &s.config.ffmpeg, &s.config.cache_dir)
            .with_turn(s.segments_turn.clone());
    let n = detector
        .run_pass_until(|| ctx.cancelled())
        .await
        .map_err(|e| e.to_string())?;
    tracing::info!(seasons = n, "media segment scan finished");
    Ok(())
}

// ---- Download missing lyrics --------------------------------------------

/// How long a LRCLIB miss stands before the task asks again (as lookups
/// from clients).
const LYRICS_RETRY_DAYS: i64 = 30;

/// "Download missing lyrics": look every track without lyrics up in the
/// local LRCLIB dump, then on the LRCLIB website, unless the library
/// disabled that fetcher. Misses from before the dump in use was put in
/// place are tried again.
pub async fn run_missing_lyrics(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    let dump = s.lyrics_dump.get().await;
    if s.lrclib.is_none() && dump.is_none() {
        tracing::info!("LRCLIB is turned off in the config; nothing to do");
        return Ok(());
    }
    let libs = s.db.libraries().await.map_err(|e| e.to_string())?;
    let mut retry_before = Utc::now() - chrono::Duration::days(LYRICS_RETRY_DAYS);
    if let Some(d) = &dump {
        retry_before = retry_before.max(d.installed);
    }
    let (mut found, mut looked) = (0usize, 0usize);
    for (i, lib) in libs.iter().enumerate() {
        if provider_disabled(lib, "DisabledLyricFetchers", "LrcLib") {
            continue;
        }
        let mut after = None;
        loop {
            if ctx.cancelled() {
                return Ok(());
            }
            let page =
                s.db.tracks_needing_lyrics(lib.id, retry_before, after, PAGE)
                    .await
                    .map_err(|e| e.to_string())?;
            let Some(last) = page.last().copied() else {
                break;
            };
            after = Some(last);
            for id in page {
                if ctx.cancelled() {
                    return Ok(());
                }
                let Some(item) = s.db.item(id).await.map_err(|e| e.to_string())? else {
                    continue;
                };
                looked += 1;
                match crate::routes::lyrics::find_lyrics(s, &item).await {
                    Ok(f) => {
                        found += usize::from(f.lyrics.is_some());
                        if f.asked_website {
                            // Be gentle with a free service.
                            tokio::time::sleep(Duration::from_millis(250)).await;
                        }
                    }
                    Err(e) => tracing::warn!(item = %id, error = %e, "lyrics lookup"),
                }
            }
            library_progress(ctx, i, libs.len(), 0.5);
        }
        library_progress(ctx, i, libs.len(), 1.0);
    }
    tracing::info!(looked, found, "missing lyrics downloaded");
    Ok(())
}

// ---- Download missing subtitles -----------------------------------------

/// Jellyfin's `SubtitleOptions` and the per-library overrides.
#[derive(Debug, Clone, PartialEq)]
struct SubtitlePlan {
    languages: Vec<String>,
    skip_if_embedded: bool,
    skip_if_audio_matches: bool,
    perfect_match: bool,
}

/// A library's subtitle settings: its own when it lists languages (even
/// none), else the server's `subtitles` configuration.
fn subtitle_plan(lib: &LibraryRecord, server: &Value) -> SubtitlePlan {
    let flag = |v: &Value, k: &str, d: bool| v.get(k).and_then(Value::as_bool).unwrap_or(d);
    match string_list(lib.options.get("SubtitleDownloadLanguages")) {
        Some(languages) => SubtitlePlan {
            languages,
            skip_if_embedded: library_flag(lib, "SkipSubtitlesIfEmbeddedSubtitlesPresent", false),
            skip_if_audio_matches: library_flag(lib, "SkipSubtitlesIfAudioTrackMatches", true),
            perfect_match: library_flag(lib, "RequirePerfectSubtitleMatch", true),
        },
        None => SubtitlePlan {
            languages: string_list(server.get("DownloadLanguages")).unwrap_or_default(),
            skip_if_embedded: flag(server, "SkipIfEmbeddedSubtitlesPresent", false),
            skip_if_audio_matches: flag(server, "SkipIfAudioTrackMatches", true),
            perfect_match: flag(server, "RequirePerfectMatch", true),
        },
    }
}

/// Whether a video already has what upstream's `SubtitleDownloader` looks
/// for before downloading `lang`.
fn subtitle_wanted(streams: &[MediaStream], lang: &str, plan: &SubtitlePlan) -> bool {
    let same = |s: &MediaStream| {
        s.language
            .as_deref()
            .is_some_and(|l| l.eq_ignore_ascii_case(lang))
    };
    if plan.skip_if_audio_matches {
        let audio: Vec<&MediaStream> = streams.iter().filter(|s| s.kind == "Audio").collect();
        let main = audio
            .iter()
            .find(|s| s.is_default)
            .or_else(|| audio.first());
        if main.is_some_and(|a| same(a)) {
            return false;
        }
    }
    !streams
        .iter()
        .filter(|s| s.kind == "Subtitle" && same(s))
        .any(|s| s.is_external || plan.skip_if_embedded)
}

/// When to try a video and language again after an attempt.
fn subtitle_retry_after(outcome: &str) -> chrono::Duration {
    match outcome {
        "downloaded" => chrono::Duration::days(3650),
        "none" => chrono::Duration::days(7),
        _ => chrono::Duration::days(1),
    }
}

/// OpenSubtitles answers that mean "no more today" (or never, with these
/// credentials): stop the run rather than fail every video.
fn subtitle_quota_hit(e: &jf_subtitles::opensubtitles::OsError) -> bool {
    matches!(
        e,
        jf_subtitles::opensubtitles::OsError::Api {
            status: 401 | 403 | 406 | 429,
            ..
        }
    )
}

/// "Download missing subtitles", from OpenSubtitles.
pub async fn run_missing_subtitles(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    if !s.opensubtitles.is_configured() {
        tracing::info!("OpenSubtitles is not set up; nothing to download");
        return Ok(());
    }
    let server =
        s.db.config_document("subtitles")
            .await
            .map_err(|e| e.to_string())?
            .unwrap_or(Value::Null);
    let libs = s.db.libraries().await.map_err(|e| e.to_string())?;
    let mut saved = 0usize;
    for (i, lib) in libs.iter().enumerate() {
        let plan = subtitle_plan(lib, &server);
        if plan.languages.is_empty()
            || provider_disabled(
                lib,
                "DisabledSubtitleFetchers",
                jf_subtitles::opensubtitles::PROVIDER,
            )
        {
            continue;
        }
        let mut after = None;
        loop {
            let page =
                s.db.videos_in_library(lib.id, after, PAGE)
                    .await
                    .map_err(|e| e.to_string())?;
            let Some(last) = page.last().copied() else {
                break;
            };
            after = Some(last);
            for id in page {
                if ctx.cancelled() {
                    return Ok(());
                }
                match subtitles_for_video(s, id, &plan).await {
                    Ok(n) => saved += n,
                    Err(SubtitleStop(msg)) => {
                        tracing::warn!(error = %msg, "OpenSubtitles refused; stopping until the next run");
                        tracing::info!(saved, "missing subtitles downloaded");
                        return Ok(());
                    }
                }
            }
        }
        library_progress(ctx, i, libs.len(), 1.0);
    }
    tracing::info!(saved, "missing subtitles downloaded");
    Ok(())
}

struct SubtitleStop(String);

/// Fetch each wanted language for one video. Returns how many were saved.
async fn subtitles_for_video(
    s: &AppState,
    id: JfId,
    plan: &SubtitlePlan,
) -> Result<usize, SubtitleStop> {
    use jf_subtitles::opensubtitles::{Query, moviehash};
    let Ok(Some(item)) = s.db.item(id).await else {
        return Ok(0);
    };
    let Some(path) = item.path.clone() else {
        return Ok(0);
    };
    let mut streams = crate::item_dto::media_info(&item)
        .map(|m| m.streams)
        .unwrap_or_default();
    streams.extend(crate::item_dto::external_streams(&item).await);
    let mut saved = 0;
    let mut hash = None;
    for lang in &plan.languages {
        if !subtitle_wanted(&streams, lang, plan) {
            continue;
        }
        if let Ok(Some((tried, outcome))) = s.db.subtitle_attempt(id, lang).await
            && Utc::now() - tried < subtitle_retry_after(&outcome)
        {
            continue;
        }
        if hash.is_none() {
            hash = Some(moviehash(Path::new(&path)).await.ok());
        }
        let series = match item.series_id {
            Some(sid) => s.db.item(sid).await.ok().flatten(),
            None => None,
        };
        let pid = |it: &jf_db::Item, key: &str| crate::routes::subtitles::provider_id(it, key);
        let query = Query {
            language: lang.clone(),
            is_episode: item.kind == jf_core::item::ItemKind::Episode,
            name: item.name.clone(),
            year: item.production_year,
            imdb_id: pid(&item, "Imdb"),
            tmdb_id: pid(&item, "Tmdb"),
            series_imdb_id: series.as_ref().and_then(|x| pid(x, "Imdb")),
            series_tmdb_id: series.as_ref().and_then(|x| pid(x, "Tmdb")),
            series_name: series.as_ref().map(|x| x.name.clone()),
            season: item.parent_index_number,
            episode: item.index_number,
            moviehash: hash.clone().flatten(),
            perfect_match: plan.perfect_match,
        };
        let outcome = match fetch_best_subtitle(s, &query, &path).await {
            Ok(true) => {
                saved += 1;
                "downloaded"
            }
            Ok(false) => "none",
            Err(e) if subtitle_quota_hit(&e) => return Err(SubtitleStop(e.to_string())),
            Err(e) => {
                subtitle_download_failed(s, &item, &e.to_string()).await;
                "error"
            }
        };
        if let Err(e) = s.db.record_subtitle_attempt(id, lang, outcome).await {
            tracing::warn!(error = %e, "recording a subtitle attempt");
        }
    }
    Ok(saved)
}

/// Search, and save the best result beside the video. `false` when
/// nothing matched.
async fn fetch_best_subtitle(
    s: &AppState,
    query: &jf_subtitles::opensubtitles::Query,
    video: &str,
) -> Result<bool, jf_subtitles::opensubtitles::OsError> {
    let results = s.opensubtitles.search(query).await?;
    let best = results
        .iter()
        .filter(|r| !query.perfect_match || r.is_hash_match)
        .find(|r| !r.ai_translated && !r.machine_translated)
        .or_else(|| results.first().filter(|_| !query.perfect_match));
    let Some(best) = best else {
        return Ok(false);
    };
    let d = s.opensubtitles.download(&best.id).await?;
    let Some(target) = crate::routes::subtitles::subtitle_file_name(
        Path::new(video),
        &d.three_letter_language,
        d.forced,
        d.hearing_impaired,
        &jf_subtitles::canonical_format(&d.format),
    ) else {
        return Ok(false);
    };
    let path = crate::routes::subtitles::save_beside(target, &d.bytes).await?;
    tracing::info!(path = %path.display(), "subtitle downloaded");
    Ok(true)
}

/// Upstream's `SubtitleDownloadFailure` activity entry.
async fn subtitle_download_failed(s: &AppState, item: &jf_db::Item, error: &str) {
    crate::activity::record_activity(
        s,
        NewActivity {
            name: format!(
                "Subtitles failed to download from {} for {}",
                jf_subtitles::opensubtitles::PROVIDER,
                item.name
            ),
            kind: "SubtitleDownloadFailure".into(),
            item_id: Some(item.id.to_n()),
            short_overview: Some(error.to_owned()),
            severity: Some("Error".into()),
            ..NewActivity::default()
        },
    )
    .await;
}

// ---- Audio Normalization ------------------------------------------------

/// The integrated loudness ffmpeg's `ebur128` filter reports in its
/// summary (`I: -14.2 LUFS`).
fn parse_integrated_lufs(stderr: &str) -> Option<f64> {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find_map(|l| {
            l.strip_prefix("I:")?
                .trim()
                .strip_suffix("LUFS")?
                .trim()
                .parse::<f64>()
                .ok()
        })
        .filter(|v| v.is_finite())
}

/// Measure one file's integrated loudness.
async fn measure_track_loudness(ffmpeg: &Path, file: &str) -> Option<f64> {
    let out = tokio::process::Command::new(ffmpeg)
        .args(["-hide_banner", "-nostats", "-i", file])
        .args([
            "-map",
            "0:a:0",
            "-af",
            "ebur128=framelog=quiet",
            "-f",
            "null",
            "-",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    parse_integrated_lufs(&String::from_utf8_lossy(&out.stderr))
}

/// An album's loudness from its tracks': the run-time weighted mean of
/// their power. Close to measuring the joined tracks, as Jellyfin does,
/// without decoding the album twice. `None` until every track (at least
/// two) is measured.
fn album_lufs(tracks: &[(Option<f64>, Option<i64>)]) -> Option<f64> {
    if tracks.len() < 2 {
        return None;
    }
    let (mut power, mut weight) = (0.0, 0.0);
    for (lufs, ticks) in tracks {
        #[allow(clippy::cast_precision_loss)]
        let w = ticks.filter(|t| *t > 0).map_or(1.0, |t| t as f64);
        power += w * 10f64.powf((*lufs)? / 10.0);
        weight += w;
    }
    (power > 0.0).then(|| 10.0 * (power / weight).log10())
}

/// "Audio Normalization": measure each track's loudness (libraries with
/// `EnableLUFSScan` on), then each album's.
pub async fn run_audio_normalization(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    let libs: Vec<LibraryRecord> =
        s.db.libraries()
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            // Off unless asked for, as upstream: it decodes every track.
            .filter(|l| library_flag(l, "EnableLUFSScan", false))
            .collect();
    let mut albums: BTreeSet<JfId> = BTreeSet::new();
    let mut measured = 0usize;
    for (i, lib) in libs.iter().enumerate() {
        let mut after = None;
        loop {
            let page =
                s.db.tracks_needing_loudness(lib.id, after, PAGE)
                    .await
                    .map_err(|e| e.to_string())?;
            let Some(last) = page.last() else {
                break;
            };
            after = Some(last.id);
            for t in page {
                // Waits while a video plays or a stream is encoded.
                if !ctx.pause_point().await {
                    return Ok(());
                }
                let (key, value) = match measure_track_loudness(&s.config.ffmpeg, &t.path).await {
                    Some(l) => {
                        measured += 1;
                        ("LUFS", json!((l * 100.0).round() / 100.0))
                    }
                    // Remembered, so a file ffmpeg can't read isn't retried
                    // every night.
                    None => ("LufsFailed", json!(true)),
                };
                s.db.set_metadata_value(t.id, key, &value)
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(a) = t.album_id {
                    albums.insert(a);
                }
            }
            library_progress(ctx, i, libs.len(), 0.5);
        }
        library_progress(ctx, i, libs.len(), 1.0);
    }
    let mut album_count = 0usize;
    for album in albums {
        let tracks =
            s.db.album_loudness(album)
                .await
                .map_err(|e| e.to_string())?;
        if let Some(l) = album_lufs(&tracks) {
            let l = (l * 100.0).round() / 100.0;
            s.db.set_metadata_value(album, "LUFS", &json!(l))
                .await
                .map_err(|e| e.to_string())?;
            album_count += 1;
        }
    }
    tracing::info!(
        tracks = measured,
        albums = album_count,
        "audio normalization finished"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib(options: Value) -> LibraryRecord {
        LibraryRecord {
            id: JfId::new_random(),
            name: "L".into(),
            collection_type: None,
            paths: Vec::new(),
            options,
            last_scan_at: None,
        }
    }

    fn stream(kind: &str, lang: &str, external: bool, default: bool) -> MediaStream {
        MediaStream {
            kind: kind.into(),
            language: Some(lang.into()),
            is_external: external,
            is_default: default,
            ..MediaStream::default()
        }
    }

    #[test]
    fn ebur128_summary() {
        let err = "[Parsed_ebur128_0 @ 0x1] Summary:\n\n  Integrated loudness:\n    I:         -16.4 LUFS\n    Threshold: -26.7 LUFS\n\n  Loudness range:\n    LRA:         6.1 LU\n";
        assert_eq!(parse_integrated_lufs(err), Some(-16.4));
        assert_eq!(parse_integrated_lufs("no audio"), None);
    }

    #[test]
    fn album_loudness_is_a_power_mean() {
        let same = [(Some(-14.0), Some(100)), (Some(-14.0), Some(300))];
        assert!((album_lufs(&same).unwrap() + 14.0).abs() < 1e-9);
        // A long loud track pulls the album up more than a short quiet one.
        let mixed = [(Some(-10.0), Some(900)), (Some(-20.0), Some(100))];
        let l = album_lufs(&mixed).unwrap();
        assert!(l > -11.0 && l < -10.0, "{l}");
        assert_eq!(album_lufs(&[(Some(-14.0), Some(1))]), None);
        assert_eq!(album_lufs(&[(Some(-14.0), Some(1)), (None, Some(1))]), None);
    }

    #[test]
    fn subtitle_settings_come_from_the_library_first() {
        let server = json!({ "DownloadLanguages": ["eng"], "SkipIfAudioTrackMatches": false });
        let plan = subtitle_plan(&lib(json!({})), &server);
        assert_eq!(plan.languages, ["eng"]);
        assert!(!plan.skip_if_audio_matches);
        assert!(plan.perfect_match);
        let own =
            lib(json!({ "SubtitleDownloadLanguages": [], "RequirePerfectSubtitleMatch": false }));
        let plan = subtitle_plan(&own, &server);
        assert!(plan.languages.is_empty());
        assert!(plan.skip_if_audio_matches);
        assert!(!plan.perfect_match);
    }

    #[test]
    fn which_videos_want_subtitles() {
        let plan = SubtitlePlan {
            languages: vec!["eng".into()],
            skip_if_embedded: false,
            skip_if_audio_matches: true,
            perfect_match: true,
        };
        // English audio: no English subtitles needed.
        assert!(!subtitle_wanted(
            &[stream("Audio", "eng", false, true)],
            "eng",
            &plan
        ));
        // Japanese audio with an embedded English track: still wanted,
        // unless embedded ones count.
        let jp = [
            stream("Audio", "jpn", false, true),
            stream("Subtitle", "eng", false, false),
        ];
        assert!(subtitle_wanted(&jp, "eng", &plan));
        let embedded_counts = SubtitlePlan {
            skip_if_embedded: true,
            ..plan.clone()
        };
        assert!(!subtitle_wanted(&jp, "eng", &embedded_counts));
        // An English file beside it always counts.
        let external = [
            stream("Audio", "jpn", false, true),
            stream("Subtitle", "eng", true, false),
        ];
        assert!(!subtitle_wanted(&external, "eng", &plan));
    }

    #[test]
    fn disabled_fetchers() {
        let l = lib(json!({ "DisabledLyricFetchers": ["lrclib"] }));
        assert!(provider_disabled(&l, "DisabledLyricFetchers", "LrcLib"));
        assert!(!provider_disabled(
            &l,
            "DisabledSubtitleFetchers",
            "Open Subtitles"
        ));
    }
}

// ---- Refresh People -----------------------------------------------------

/// "Refresh People": record every credited name so its id resolves, and
/// forget people nothing credits any more. Photos stay fetched on first
/// view: metadata services name full-size originals, and fetching one per
/// credited person ahead of time would cost gigabytes.
pub async fn run_people_refresh(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    s.db.sync_names().await.map_err(|e| e.to_string())?;
    ctx.report_progress(50.0);
    let gone =
        s.db.prune_uncredited_people()
            .await
            .map_err(|e| e.to_string())?;
    tracing::info!(removed = gone, "people refreshed");
    Ok(())
}

// ---- Extract Chapter Images ---------------------------------------------

/// Where a video's chapter images are kept: `<data>/chapters/<id>/<n>.jpg`.
pub fn chapter_image_path(s: &AppState, item: JfId, index: usize) -> std::path::PathBuf {
    s.config
        .data_dir
        .join("chapters")
        .join(item.to_n())
        .join(format!("{index}.jpg"))
}

/// When to take a chapter's picture: its start, but not the very first
/// frame of the film (usually black), and never past the end.
fn chapter_image_time(start_ticks: i64, runtime_ticks: Option<i64>) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let start = start_ticks.max(0) as f64 / 10_000_000.0;
    #[allow(clippy::cast_precision_loss)]
    let end = runtime_ticks.map_or(f64::MAX, |t| t as f64 / 10_000_000.0);
    let at = if start < 1.0 {
        10.0_f64.min(end * 0.1)
    } else {
        start
    };
    at.min((end - 1.0).max(0.0))
}

fn chapter_image_command(
    s: &AppState,
    video: &str,
    stream: &MediaStream,
    at: f64,
    out: &Path,
) -> tokio::process::Command {
    let mut filters = vec!["scale=w='min(1280,iw)':h=-2".to_owned()];
    if matches!(
        stream.color_transfer.as_deref(),
        Some("smpte2084" | "arib-std-b67")
    ) {
        use jf_transcode::command::CpuTonemap;
        match s.transcoder.hardware().toolbox.cpu_tonemap {
            CpuTonemap::Tonemapx => filters.push(
                "tonemapx=tonemap=bt2390:desat=0:peak=100:t=bt709:m=bt709:p=bt709:format=yuv420p"
                    .to_owned(),
            ),
            CpuTonemap::Zscale => filters.push(
                "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
                 tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv"
                    .to_owned(),
            ),
            CpuTonemap::None => {}
        }
    }
    filters.push("format=yuvj420p".to_owned());
    let mut cmd = tokio::process::Command::new(&s.config.ffmpeg);
    cmd.args(["-hide_banner", "-v", "error", "-y", "-skip_frame", "nokey"])
        .args(["-ss", &format!("{at:.3}"), "-i", video])
        .args(["-map", &format!("0:{}", stream.index), "-frames:v", "1"])
        .args(["-vf", &filters.join(","), "-q:v", "4"])
        .arg(out)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true);
    cmd
}

/// "Extract Chapter Images": a picture per chapter, for videos in
/// libraries with `EnableChapterImageExtraction` on.
pub async fn run_chapter_images(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    // Resume where a stopped run got to.
    let mut after: Option<JfId> = ctx.checkpoint().flatten();
    let mut made = 0usize;
    loop {
        ctx.save_checkpoint(&after).await;
        let page =
            s.db.chapter_image_videos(after, PAGE)
                .await
                .map_err(|e| e.to_string())?;
        let Some(last) = page.last() else {
            break;
        };
        after = Some(last.0);
        for (id, path, info) in page {
            if !ctx.pause_point().await {
                return Ok(());
            }
            let Ok(info) = serde_json::from_value::<jf_core::media::MediaInfo>(info) else {
                continue;
            };
            let Some(video) = jf_transcode::decision::main_video(&info) else {
                continue;
            };
            let file_time = tokio::fs::metadata(&path)
                .await
                .and_then(|m| m.modified())
                .ok();
            for (n, ch) in info.chapters.iter().enumerate() {
                let out = chapter_image_path(s, id, n);
                // Made since the file last changed: keep it.
                if let (Ok(m), Some(f)) = (
                    tokio::fs::metadata(&out).await.and_then(|m| m.modified()),
                    file_time,
                ) && m >= f
                {
                    continue;
                }
                if let Some(dir) = out.parent() {
                    tokio::fs::create_dir_all(dir)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                let at = chapter_image_time(ch.start_position_ticks, info.run_time_ticks);
                match chapter_image_command(s, &path, video, at, &out)
                    .status()
                    .await
                {
                    Ok(st) if st.success() => made += 1,
                    _ => {
                        tracing::debug!(%path, chapter = n, "no chapter image");
                        let _ = tokio::fs::remove_file(&out).await;
                    }
                }
            }
        }
    }
    tracing::info!(images = made, "chapter images extracted");
    Ok(())
}

// ---- Keyframe Extraction ------------------------------------------------

/// Parse `ffprobe -show_entries packet=pts_time,flags -of csv=p=0`: the
/// times of packets flagged `K`, ascending.
fn keyframes_from_packets(out: &str) -> Vec<f64> {
    let mut times: Vec<f64> = out
        .lines()
        .filter_map(|l| {
            let (t, flags) = l.trim().split_once(',')?;
            flags.starts_with('K').then(|| t.parse::<f64>().ok())?
        })
        .filter(|t| t.is_finite())
        .collect();
    times.sort_by(f64::total_cmp);
    times.dedup();
    times
}

/// The file's start time (`format=start_time`): ffmpeg's `-ss` counts
/// from it, so keyframes are kept relative to it. MPEG-TS recordings often
/// start far from zero.
async fn probe_start_time(s: &AppState, path: &str) -> Option<f64> {
    let out = tokio::process::Command::new(&s.config.ffprobe)
        .args(["-v", "error", "-show_entries", "format=start_time"])
        .args(["-of", "csv=p=0", path])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|t| t.is_finite())
}

/// Keyframe times relative to the file's start, if they make a usable
/// grid: the first near the start and none past the end.
pub fn keyframe_grid(times: &[f64], start: f64, duration: Option<f64>) -> Option<Vec<f64>> {
    let rel: Vec<f64> = times.iter().map(|t| (t - start).max(0.0)).collect();
    let first = *rel.first()?;
    let end = duration.unwrap_or(f64::MAX);
    (first < 1.0 && rel.iter().all(|t| *t <= end + 1.0)).then_some(rel)
}

/// Every keyframe of a file's video stream, read by ffprobe, relative to
/// the file's start.
async fn probe_keyframes(
    s: &AppState,
    path: &str,
    stream: i32,
    duration: Option<f64>,
) -> Option<Vec<f64>> {
    let out = tokio::process::Command::new(&s.config.ffprobe)
        .args(["-v", "error", "-select_streams", &stream.to_string()])
        .args([
            "-show_entries",
            "packet=pts_time,flags",
            "-of",
            "csv=p=0",
            path,
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let times = keyframes_from_packets(&String::from_utf8_lossy(&out.stdout));
    let start = probe_start_time(s, path).await.unwrap_or(0.0);
    keyframe_grid(&times, start, duration)
}

/// A file's size and mtime (seconds), what stored keyframes are valid for.
pub async fn file_stamp(path: &Path) -> Option<(i64, i64)> {
    let m = tokio::fs::metadata(path).await.ok()?;
    let mtime = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some((i64::try_from(m.len()).ok()?, i64::try_from(mtime).ok()?))
}

/// "Keyframe Extractor": find and keep the keyframes of every video whose
/// container has no index read on demand (anything but Matroska with
/// Cues), so their video can be copied instead of encoded. No default
/// triggers, as upstream: it reads every such file whole.
pub async fn run_keyframe_extraction(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    // Resume where a stopped run got to.
    let mut after: Option<JfId> = ctx.checkpoint().flatten();
    let (mut found, mut skipped) = (0usize, 0usize);
    loop {
        ctx.save_checkpoint(&after).await;
        let page =
            s.db.probed_videos(after, PAGE)
                .await
                .map_err(|e| e.to_string())?;
        let Some(last) = page.last() else {
            break;
        };
        after = Some(last.0);
        for (_, path, info) in page {
            if !ctx.pause_point().await {
                return Ok(());
            }
            let Ok(info) = serde_json::from_value::<jf_core::media::MediaInfo>(info) else {
                continue;
            };
            let Some(video) = jf_transcode::decision::main_video(&info) else {
                continue;
            };
            let p = Path::new(&path);
            // The on-demand index covers it.
            if s.transcoder
                .keyframes(p, info.container.as_deref(), video.index)
                .await
                .is_some()
            {
                skipped += 1;
                continue;
            }
            let Some((size, mtime)) = file_stamp(p).await else {
                continue;
            };
            if s.db
                .stored_keyframes(&path, size, mtime)
                .await
                .map_err(|e| e.to_string())?
                .is_some()
            {
                skipped += 1;
                continue;
            }
            #[allow(clippy::cast_precision_loss)]
            let duration = info.run_time_ticks.map(|t| t as f64 / 10_000_000.0);
            // A whole file is read: give way part way if a video starts.
            // Dropped part way: the same file again once it's quiet.
            let probed = loop {
                if let Some(p) = ctx
                    .unless_preempted(probe_keyframes(s, &path, video.index, duration))
                    .await
                {
                    break p;
                }
                if !ctx.pause_point().await {
                    return Ok(());
                }
            };
            if let Some(times) = probed {
                s.db.store_keyframes(&path, size, mtime, &times)
                    .await
                    .map_err(|e| e.to_string())?;
                found += 1;
            }
        }
    }
    let pruned = s.db.prune_keyframes().await.map_err(|e| e.to_string())?;
    tracing::info!(found, skipped, pruned, "keyframes extracted");
    Ok(())
}

#[cfg(test)]
mod batch3_tests {
    use super::*;

    #[test]
    fn packet_keyframes() {
        let out = "0.000000,K__\n0.041708,___\n2.002000,K__\nN/A,K__\n2.002000,K_\n";
        assert_eq!(keyframes_from_packets(out), vec![0.0, 2.002]);
    }

    #[test]
    fn keyframes_are_relative_to_the_start() {
        // An MPEG-TS recording starting at 1000 s.
        let grid = keyframe_grid(&[1000.0, 1002.0, 1004.0], 1000.0, Some(6.0)).unwrap();
        assert_eq!(grid, vec![0.0, 2.0, 4.0]);
        // Not anchored at the start, or past the end: no grid, so encode.
        assert!(keyframe_grid(&[1000.0, 1002.0], 0.0, Some(6.0)).is_none());
        assert!(keyframe_grid(&[5.0, 7.0], 0.0, Some(60.0)).is_none());
    }

    #[test]
    fn chapter_times() {
        // The first chapter: ten seconds in, or a tenth of a short video.
        assert!((chapter_image_time(0, Some(3_600 * 10_000_000)) - 10.0).abs() < 1e-9);
        assert!((chapter_image_time(0, Some(30 * 10_000_000)) - 3.0).abs() < 1e-9);
        assert!((chapter_image_time(600 * 10_000_000, None) - 600.0).abs() < 1e-9);
        // Never past the end.
        assert!((chapter_image_time(100 * 10_000_000, Some(50 * 10_000_000)) - 49.0).abs() < 1e-9);
    }
}
