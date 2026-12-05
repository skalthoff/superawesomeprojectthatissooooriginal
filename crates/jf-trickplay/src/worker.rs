//! The background job: make tile sets for videos that have none, one at a
//! time, newest first. After each library refresh it covers libraries
//! that extract during the scan; once a day, and when run from the
//! dashboard, every library with trickplay on. Also moves tile sets
//! between the data folder and the media when a library's "save with
//! media" setting changes.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use jf_core::background::{Blocker, Turn};
use jf_db::{Db, TrickplayScope};
use tokio::sync::{Notify, broadcast};

use crate::{Generator, Thumbs, item_dir, media_dir, place_set, set_name};

#[derive(Default)]
struct State {
    running: AtomicBool,
    moving: AtomicBool,
    stop: AtomicBool,
    /// Videos handled in this pass, and how many there were to do.
    done: AtomicI64,
    total: AtomicI64,
    wake: Notify,
}

/// Where a job stands, for the scheduled-task list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    pub running: bool,
    /// Percent of this pass done, while running.
    pub percent: Option<f64>,
}

/// Runs the generator in the background. Cheap to clone.
#[derive(Clone)]
pub struct Worker {
    db: Db,
    generator: Generator,
    /// The server-wide switch; a library's own setting wins.
    enabled: bool,
    state: Arc<State>,
    /// When it may use the GPU and the disks.
    turn: Turn,
}

impl Worker {
    #[must_use]
    pub fn new(db: Db, generator: Generator, enabled: bool) -> Self {
        Self {
            db,
            generator,
            enabled,
            state: Arc::default(),
            turn: Turn::always(),
        }
    }

    /// Take turns with playback through `turn` (by default it never waits).
    #[must_use]
    pub fn with_turn(mut self, turn: Turn) -> Self {
        self.turn = turn;
        self
    }

    /// The worker's turn.
    #[must_use]
    pub fn turn(&self) -> &Turn {
        &self.turn
    }

    /// While a pass waits for playback to leave the machine: why.
    #[must_use]
    pub fn waiting(&self) -> Option<Blocker> {
        if self.state.running.load(Ordering::Relaxed) {
            self.turn.waiting()
        } else {
            None
        }
    }

    /// Wait for the turn; false if the pass was stopped meanwhile.
    async fn my_turn(&self) -> bool {
        loop {
            if self.state.stop.load(Ordering::Relaxed) {
                return false;
            }
            if self.turn.blocker().is_none() && self.turn.try_lane() {
                return true;
            }
            tokio::select! {
                () = self.turn.wait() => {}
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    }

    #[must_use]
    pub fn generator(&self) -> &Generator {
        &self.generator
    }

    #[must_use]
    pub fn progress(&self) -> Progress {
        let running = self.state.running.load(Ordering::Relaxed);
        let total = self.state.total.load(Ordering::Relaxed);
        let done = self.state.done.load(Ordering::Relaxed);
        Progress {
            running,
            percent: (running && total > 0)
                .then(|| (done as f64 * 100.0 / total as f64).min(100.0)),
        }
    }

    /// Whether tile sets are being moved.
    #[must_use]
    pub fn moving(&self) -> bool {
        self.state.moving.load(Ordering::Relaxed)
    }

    /// Start a pass over every library now (the dashboard's "run" button,
    /// or a refresh that asked for tiles to be made again).
    pub fn trigger(&self) {
        self.state.wake.notify_one();
    }

    /// Stop the running pass after the video in hand.
    pub fn stop(&self) {
        if self.state.running.load(Ordering::Relaxed) {
            self.state.stop.store(true, Ordering::Relaxed);
        }
    }

    fn min_ticks(&self) -> i64 {
        self.generator.interval_ms() * 10_000
    }

    fn scope(&self, after_scan: bool) -> TrickplayScope {
        TrickplayScope {
            enabled: self.enabled,
            after_scan,
        }
    }

    /// Handle every video that needs it: only in libraries that extract
    /// during the scan when `after_scan`. Returns how many were handled.
    ///
    /// # Errors
    /// If the database fails.
    pub async fn run_pass(&self, after_scan: bool) -> Result<usize, jf_db::DbError> {
        let s = &self.state;
        if s.running.swap(true, Ordering::Relaxed) {
            return Ok(0);
        }
        s.stop.store(false, Ordering::Relaxed);
        s.done.store(0, Ordering::Relaxed);
        let r = self.pass(self.scope(after_scan)).await;
        self.turn.release();
        s.running.store(false, Ordering::Relaxed);
        s.stop.store(false, Ordering::Relaxed);
        r
    }

    async fn pass(&self, scope: TrickplayScope) -> Result<usize, jf_db::DbError> {
        let s = &self.state;
        let (_, waiting) = self.db.trickplay_progress(scope, self.min_ticks()).await?;
        s.total.store(waiting, Ordering::Relaxed);
        let mut seen = HashSet::new();
        let mut done = 0;
        loop {
            let batch = self
                .db
                .trickplay_candidates(scope, self.min_ticks(), 16)
                .await?;
            let fresh: Vec<_> = batch.into_iter().filter(|c| seen.insert(c.id)).collect();
            if fresh.is_empty() {
                return Ok(done);
            }
            for c in fresh {
                // Playback first: wait while it needs the GPU or the disks.
                if !self.my_turn().await {
                    tracing::info!(done, "trickplay stopped");
                    return Ok(done);
                }
                let started = std::time::Instant::now();
                let made = tokio::select! {
                    r = self.generator.run(&c) => r,
                    () = self.turn.lost() => {
                        // Dropped part way (ffmpeg is killed); made again
                        // on a later pass.
                        tracing::debug!(path = %c.path, "trickplay gave way to playback");
                        seen.remove(&c.id);
                        continue;
                    }
                };
                match made {
                    Ok((sets, how)) => {
                        self.db.save_trickplay(c.id, &sets).await?;
                        match how {
                            Thumbs::Made { gpu } => tracing::info!(
                                path = %c.path,
                                gpu,
                                secs = started.elapsed().as_secs(),
                                "trickplay thumbnails made"
                            ),
                            Thumbs::Reused(from) => tracing::debug!(
                                path = %c.path,
                                from = %from.display(),
                                "trickplay tiles reused"
                            ),
                        }
                    }
                    Err(e) => {
                        if crate::generate::quiet_failure(&e) {
                            tracing::debug!(path = %c.path, error = %e, "no trickplay thumbnails");
                        } else {
                            tracing::warn!(path = %c.path, error = %e, "no trickplay thumbnails");
                        }
                        self.db.trickplay_failed(c.id, &e).await?;
                    }
                }
                done += 1;
                s.done.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Move every tile set to where its library wants it: beside the media
    /// or in the data folder (upstream's "Migrate Trickplay Image
    /// Location"). Returns how many sets moved; a set that can't be
    /// written beside read-only media stays where it is.
    ///
    /// # Errors
    /// If the database fails.
    pub async fn move_pass(&self) -> Result<usize, jf_db::DbError> {
        if self.state.moving.swap(true, Ordering::Relaxed) {
            return Ok(0);
        }
        let r = self.moves().await;
        self.state.moving.store(false, Ordering::Relaxed);
        r
    }

    async fn moves(&self) -> Result<usize, jf_db::DbError> {
        let placements = self.db.trickplay_placements().await?;
        let ids: Vec<_> = placements.iter().map(|(id, _, _)| *id).collect();
        let sets = self.db.trickplay_infos(&ids).await?;
        let root = self.generator.root();
        let mut moved = 0;
        for (id, path, with_media) in placements {
            for i in sets.get(&id).into_iter().flatten() {
                let name = set_name(i.width, i.tile_width, i.tile_height);
                let ours = item_dir(root, id).join(&name);
                let beside = media_dir(&path).join(&name);
                let (from, to) = if with_media {
                    (ours, beside)
                } else {
                    (beside, ours)
                };
                if !has_tiles(&from) || has_tiles(&to) {
                    continue;
                }
                match place_set(&from, &to).await {
                    Ok(()) => moved += 1,
                    Err(e) => tracing::warn!(
                        from = %from.display(),
                        to = %to.display(),
                        error = %e,
                        "moving trickplay tiles"
                    ),
                }
            }
            // Drop an emptied item folder in the data folder.
            let _ = tokio::fs::remove_dir(item_dir(root, id)).await;
        }
        tracing::info!(moved, "trickplay tiles moved");
        Ok(moved)
    }

    /// Run passes in the background: after each library refresh event
    /// (libraries that extract during the scan), daily, and when triggered
    /// (every library with trickplay on).
    pub fn spawn<T: Clone + Send + 'static>(
        self,
        mut events: broadcast::Receiver<T>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            // Let startup (and a first scan) settle; a click on "run"
            // meanwhile starts at once.
            let mut after_scan = tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(60)) => false,
                () = self.state.wake.notified() => false,
            };
            // The daily pass keeps its own deadline, so refresh events
            // (every 12 hours by default) don't keep putting it off.
            const DAY: Duration = Duration::from_secs(24 * 3600);
            let mut daily = tokio::time::Instant::now() + DAY;
            loop {
                if !after_scan {
                    daily = tokio::time::Instant::now() + DAY;
                }
                match self.run_pass(after_scan).await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(videos = n, "trickplay pass finished"),
                    Err(e) => tracing::warn!(error = %e, "trickplay pass failed"),
                }
                tokio::select! {
                    r = events.recv() => {
                        if matches!(r, Err(broadcast::error::RecvError::Closed)) {
                            return;
                        }
                        after_scan = true;
                    }
                    () = tokio::time::sleep_until(daily) => after_scan = false,
                    () = self.state.wake.notified() => after_scan = false,
                }
            }
        })
    }
}

fn has_tiles(dir: &Path) -> bool {
    dir.join("0.jpg").is_file()
}
