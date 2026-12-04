//! Analysing a season: chapters first, then fingerprints shared between
//! episodes for whatever the chapters didn't mark.

use std::path::PathBuf;

use jf_core::media::Chapter;

use crate::compare::{Params, best_match};
use crate::fingerprint::{FingerprintError, Fingerprinter, Window};
use crate::{Segment, SegmentKind, seconds, ticks};

/// One episode to analyse.
#[derive(Debug, Clone)]
pub struct Episode {
    pub path: PathBuf,
    pub runtime_ticks: i64,
    pub chapters: Vec<Chapter>,
}

/// How much of each episode to look at.
#[derive(Debug, Clone, Copy)]
pub struct Settings {
    /// Share of the runtime searched for an intro...
    pub intro_fraction: f64,
    /// ...but no more than this many seconds.
    pub intro_max_seconds: f64,
    /// Share of the runtime, from the end, searched for credits...
    pub credits_fraction: f64,
    /// ...but no more than this many seconds.
    pub credits_max_seconds: f64,
    /// An intro starting this close to the beginning starts at 0.
    pub snap_start_seconds: f64,
    /// Credits ending this close to the end run to the end.
    pub snap_end_seconds: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            intro_fraction: 0.25,
            intro_max_seconds: 600.0,
            credits_fraction: 0.3,
            credits_max_seconds: 420.0,
            snap_start_seconds: 5.0,
            snap_end_seconds: 10.0,
        }
    }
}

/// What analysis found for one episode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EpisodeResult {
    pub segments: Vec<Segment>,
    /// False when fingerprinting the episode failed for a reason that may
    /// pass (a missing mount, a timeout), so it should be tried again
    /// later. A file ffmpeg can't read is complete: it is tried again only
    /// once the file changes.
    pub complete: bool,
}

/// Results for each episode of a season, in the order given.
///
/// Fingerprinting failures only cost that episode its fingerprint
/// segments, and mark it incomplete; the rest of the season still works.
pub async fn analyze_season(
    fp: &Fingerprinter,
    episodes: &[Episode],
    settings: &Settings,
) -> Vec<EpisodeResult> {
    let mut complete = vec![true; episodes.len()];
    // Episodes whose fingerprinting failed: not tried again for the
    // credits after failing for the intro.
    let mut failed = vec![false; episodes.len()];
    let mut out: Vec<Vec<Segment>> = episodes
        .iter()
        .map(|e| crate::chapters::segments(&e.chapters, e.runtime_ticks))
        .collect();
    let has = |segs: &[Segment], k: SegmentKind| segs.iter().any(|s| s.kind == k);

    for kind in [SegmentKind::Intro, SegmentKind::Outro] {
        if episodes.len() < 2 || out.iter().all(|s| has(s, kind)) {
            continue;
        }
        // Each episode's search window.
        let windows: Vec<Option<Window>> = episodes
            .iter()
            .map(|e| {
                let runtime = seconds(e.runtime_ticks);
                if runtime < 120.0 {
                    return None;
                }
                Some(if kind == SegmentKind::Intro {
                    Window {
                        start: 0.0,
                        length: (runtime * settings.intro_fraction).min(settings.intro_max_seconds),
                    }
                } else {
                    let length =
                        (runtime * settings.credits_fraction).min(settings.credits_max_seconds);
                    Window {
                        start: runtime - length,
                        length,
                    }
                })
            })
            .collect();
        let mut prints: Vec<Option<Vec<u32>>> = Vec::with_capacity(episodes.len());
        for (i, (e, w)) in episodes.iter().zip(&windows).enumerate() {
            let Some(w) = w.filter(|_| !failed[i]) else {
                prints.push(None);
                continue;
            };
            match fp.fingerprint(&e.path, w).await {
                Ok(p) if !p.is_empty() => prints.push(Some(p)),
                Ok(_) => prints.push(None),
                Err(err) => {
                    let passing = !matches!(err, FingerprintError::Ffmpeg(_))
                        || !tokio::fs::try_exists(&e.path).await.unwrap_or(false);
                    if passing {
                        tracing::warn!(path = %e.path.display(), error = %err, "fingerprint failed; will retry");
                    } else {
                        tracing::warn!(path = %e.path.display(), error = %err, "fingerprint failed; skipped until the file changes");
                    }
                    complete[i] = !passing;
                    failed[i] = true;
                    prints.push(None);
                }
            }
        }
        let params = Params {
            max_length: if kind == SegmentKind::Intro {
                180.0
            } else {
                settings.credits_max_seconds
            },
            ..Params::default()
        };
        let found = tokio::task::spawn_blocking({
            let prints = prints.clone();
            let paths: Vec<PathBuf> = episodes.iter().map(|e| e.path.clone()).collect();
            move || {
                let mut best: Vec<Option<(f64, f64)>> = vec![None; prints.len()];
                for i in 0..prints.len() {
                    let Some(a) = &prints[i] else { continue };
                    for j in i + 1..prints.len() {
                        let Some(b) = &prints[j] else { continue };
                        if paths[i] == paths[j] {
                            continue;
                        }
                        if let Some(m) = best_match(a, b, &params) {
                            for (k, s, e) in [(i, m.a_start, m.a_end), (j, m.b_start, m.b_end)] {
                                if best[k].is_none_or(|(bs, be)| e - s > be - bs) {
                                    best[k] = Some((s, e));
                                }
                            }
                        }
                    }
                }
                best
            }
        })
        .await
        .unwrap_or_default();

        for (i, f) in found.into_iter().enumerate() {
            let (Some((s, e)), Some(w)) = (f, windows[i]) else {
                continue;
            };
            if has(&out[i], kind) {
                continue;
            }
            let runtime = seconds(episodes[i].runtime_ticks);
            let mut start = w.start + s;
            let mut end = w.start + e;
            if kind == SegmentKind::Intro && start <= settings.snap_start_seconds {
                start = 0.0;
            }
            if kind == SegmentKind::Outro && runtime - end <= settings.snap_end_seconds {
                end = runtime;
            }
            out[i].push(Segment {
                kind,
                start: ticks(start),
                end: ticks(end.min(runtime)),
            });
        }
    }
    for segs in &mut out {
        segs.sort_by_key(|s| s.start);
    }
    out.into_iter()
        .zip(complete)
        .map(|(segments, complete)| EpisodeResult { segments, complete })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TICKS_PER_SECOND;

    fn have_ffmpeg() -> bool {
        std::process::Command::new("ffmpeg")
            .args(["-hide_banner", "-muxers"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("chromaprint"))
    }

    #[tokio::test]
    async fn finds_intros_across_a_season() {
        if !have_ffmpeg() {
            eprintln!("ffmpeg with chromaprint not installed; skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let eps: Vec<Episode> = [(1, 0), (2, 40), (3, 60)]
            .iter()
            .map(|&(seed, pre)| Episode {
                path: crate::test_audio::episode(
                    dir.path(),
                    &format!("e{seed}.wav"),
                    seed,
                    pre,
                    600,
                ),
                runtime_ticks: 600 * TICKS_PER_SECOND,
                chapters: Vec::new(),
            })
            .collect();
        let fp = Fingerprinter::new("ffmpeg", Some(&dir.path().join("cache")));
        let got = analyze_season(&fp, &eps, &Settings::default()).await;
        assert!(got.iter().all(|r| r.complete));
        for (i, (r, pre)) in got.iter().zip([0.0, 40.0, 60.0]).enumerate() {
            let segs = &r.segments;
            let intro = segs
                .iter()
                .find(|s| s.kind == SegmentKind::Intro)
                .unwrap_or_else(|| panic!("episode {i}: {segs:?}"));
            let (s, e) = (seconds(intro.start), seconds(intro.end));
            assert!((s - pre).abs() < 2.0, "episode {i}: {s}..{e}");
            assert!((e - (pre + 30.0)).abs() < 2.0, "episode {i}: {s}..{e}");
        }
        // Credits from 555 s; the 5 s scene after them is close enough to
        // the end that they run to the end.
        for segs in got.iter().map(|r| &r.segments) {
            let outro = segs.iter().find(|s| s.kind == SegmentKind::Outro).unwrap();
            assert!((seconds(outro.start) - 555.0).abs() < 3.0, "{segs:?}");
            assert_eq!(outro.end, 600 * TICKS_PER_SECOND);
        }
    }

    #[tokio::test]
    async fn unreadable_files_wait_for_a_change_missing_ones_retry() {
        if !have_ffmpeg() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("broken.mkv");
        std::fs::write(&broken, b"not a video").unwrap();
        let eps: Vec<Episode> = [broken, dir.path().join("gone.mkv")]
            .into_iter()
            .map(|path| Episode {
                path,
                runtime_ticks: 600 * TICKS_PER_SECOND,
                chapters: Vec::new(),
            })
            .collect();
        let fp = Fingerprinter::new("ffmpeg", None);
        let got = analyze_season(&fp, &eps, &Settings::default()).await;
        assert!(
            got[0].complete,
            "ffmpeg can't read it: done until it changes"
        );
        assert!(!got[1].complete, "missing: maybe a mount, try again");
    }
}
