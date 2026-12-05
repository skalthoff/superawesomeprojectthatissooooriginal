//! The background detector: after each library refresh (and once at
//! start), analyse seasons with new or changed episodes and store what it
//! finds as media segments.

use std::path::{Path, PathBuf};
use std::time::Duration;

use jf_core::background::Turn;
use jf_core::media::MediaInfo;
use jf_db::Db;
use tokio::sync::broadcast;

use crate::analyze::{Episode, Settings, analyze_season};
use crate::fingerprint::Fingerprinter;

/// The provider name stored with detected segments. Imported ones (from
/// Intro Skipper) carry their own and are never overwritten.
pub const PROVIDER: &str = "jellyfin-rs";

/// Runs detection in the background. Cheap to clone.
#[derive(Clone)]
pub struct Detector {
    db: Db,
    fp: Fingerprinter,
    settings: Settings,
    /// When it may use the CPU and the disks.
    turn: Turn,
}

impl Detector {
    #[must_use]
    pub fn new(db: Db, ffmpeg: &Path, cache_dir: &Path) -> Self {
        Self {
            db,
            fp: Fingerprinter::new(ffmpeg, Some(cache_dir)),
            settings: Settings::default(),
            turn: Turn::always(),
        }
    }

    /// Take turns with playback through `turn` (by default it never waits).
    #[must_use]
    pub fn with_turn(mut self, turn: Turn) -> Self {
        self.turn = turn;
        self
    }

    /// Analyse every season that needs it, one at a time. Returns how many
    /// seasons were analysed.
    ///
    /// # Errors
    /// If the database fails.
    pub async fn run_pass(&self) -> Result<usize, jf_db::DbError> {
        self.run_pass_until(|| false).await
    }

    /// [`run_pass`](Self::run_pass), stopping between seasons once `stop`
    /// says so. Passes never overlap: a second waits for the first.
    ///
    /// # Errors
    /// If the database fails.
    pub async fn run_pass_until(&self, stop: impl Fn() -> bool) -> Result<usize, jf_db::DbError> {
        static PASS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _one_at_a_time = PASS.lock().await;
        let r = self.pass(stop).await;
        // Let other background work have the machine between passes.
        self.turn.release();
        r
    }

    async fn pass(&self, stop: impl Fn() -> bool) -> Result<usize, jf_db::DbError> {
        let mut done = 0;
        let mut seen = std::collections::HashSet::new();
        loop {
            let seasons = self.db.seasons_to_analyze(PROVIDER, 16).await?;
            let fresh: Vec<_> = seasons.into_iter().filter(|s| seen.insert(*s)).collect();
            if fresh.is_empty() {
                return Ok(done);
            }
            for season in fresh {
                // Playback first: wait while it needs the machine.
                loop {
                    if stop() {
                        return Ok(done);
                    }
                    if self.turn.blocker().is_none() && self.turn.try_lane() {
                        break;
                    }
                    tokio::select! {
                        () = self.turn.wait() => {}
                        () = tokio::time::sleep(Duration::from_secs(1)) => {}
                    }
                }
                tokio::select! {
                    r = self.analyze(season) => r?,
                    () = self.turn.lost() => {
                        // Dropped part way; analysed again later.
                        seen.remove(&season);
                        continue;
                    }
                }
                done += 1;
            }
        }
    }

    async fn analyze(&self, season: jf_core::id::JfId) -> Result<(), jf_db::DbError> {
        let candidates = self.db.season_candidates(season, PROVIDER).await?;
        let episodes: Vec<Episode> = candidates
            .iter()
            .map(|c| Episode {
                path: PathBuf::from(&c.path),
                runtime_ticks: c.run_time_ticks,
                chapters: c
                    .media_info
                    .clone()
                    .and_then(|m| serde_json::from_value::<MediaInfo>(m).ok())
                    .map(|m| m.chapters)
                    .unwrap_or_default(),
            })
            .collect();
        let found = analyze_season(&self.fp, &episodes, &self.settings).await;
        let mut stored = 0;
        // Every episode of ours in the season is rewritten, not only the new
        // ones: a new episode can be the first match for an older one.
        for (c, r) in candidates.iter().zip(found) {
            if !c.other_kinds.is_empty() {
                continue;
            }
            if c.analyzed && r.segments.is_empty() {
                // Keep what an earlier pass found if this one found nothing.
                continue;
            }
            let rows: Vec<(String, i64, i64)> = r
                .segments
                .iter()
                .map(|s| (s.kind.as_str().to_owned(), s.start, s.end))
                .collect();
            stored += rows.len();
            self.db
                .store_detected_segments(c.id, PROVIDER, &rows, r.complete)
                .await?;
        }
        tracing::info!(%season, episodes = candidates.len(), segments = stored, "season analysed for intros and credits");
        Ok(())
    }

    /// Run a pass now, after every library refresh event, and hourly.
    pub fn spawn<T: Clone + Send + 'static>(
        self,
        mut events: broadcast::Receiver<T>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                match self.run_pass().await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(seasons = n, "intro and credits detection finished"),
                    Err(e) => tracing::warn!(error = %e, "intro and credits detection failed"),
                }
                tokio::select! {
                    r = events.recv() => {
                        if matches!(r, Err(broadcast::error::RecvError::Closed)) {
                            return;
                        }
                    }
                    () = tokio::time::sleep(Duration::from_secs(3600)) => {}
                }
            }
        })
    }
}
