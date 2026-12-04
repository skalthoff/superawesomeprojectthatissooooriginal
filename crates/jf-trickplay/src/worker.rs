//! The background job: after each library refresh (and hourly), make tile
//! sets for videos that have none, one at a time, newest first.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use jf_db::Db;
use tokio::sync::{Notify, broadcast};

use crate::{Generator, Thumbs};

#[derive(Default)]
struct State {
    running: AtomicBool,
    stop: AtomicBool,
    /// Videos handled in this pass, and how many there were to do.
    done: AtomicI64,
    total: AtomicI64,
    wake: Notify,
}

/// Where the job stands, for the scheduled-task list.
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
    /// Make tiles on its own after scans; off, only when asked.
    automatic: bool,
    state: Arc<State>,
}

impl Worker {
    #[must_use]
    pub fn new(db: Db, generator: Generator, automatic: bool) -> Self {
        Self {
            db,
            generator,
            automatic,
            state: Arc::default(),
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

    /// Start a pass now (the dashboard's "run" button).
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

    /// Handle every video that needs it. Returns how many were handled.
    ///
    /// # Errors
    /// If the database fails.
    pub async fn run_pass(&self) -> Result<usize, jf_db::DbError> {
        let s = &self.state;
        s.running.store(true, Ordering::Relaxed);
        s.stop.store(false, Ordering::Relaxed);
        s.done.store(0, Ordering::Relaxed);
        let r = self.pass().await;
        s.running.store(false, Ordering::Relaxed);
        s.stop.store(false, Ordering::Relaxed);
        r
    }

    async fn pass(&self) -> Result<usize, jf_db::DbError> {
        let s = &self.state;
        let (_, waiting) = self.db.trickplay_progress(self.min_ticks()).await?;
        s.total.store(waiting, Ordering::Relaxed);
        let mut seen = HashSet::new();
        let mut done = 0;
        loop {
            let batch = self.db.trickplay_candidates(self.min_ticks(), 16).await?;
            let fresh: Vec<_> = batch.into_iter().filter(|c| seen.insert(c.id)).collect();
            if fresh.is_empty() {
                return Ok(done);
            }
            for c in fresh {
                if s.stop.load(Ordering::Relaxed) {
                    tracing::info!(done, "trickplay stopped");
                    return Ok(done);
                }
                let started = std::time::Instant::now();
                match self.generator.run(&c).await {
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
                        tracing::warn!(path = %c.path, error = %e, "no trickplay thumbnails");
                        self.db.trickplay_failed(c.id, &e).await?;
                    }
                }
                done += 1;
                s.done.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Run passes in the background: shortly after start, after each
    /// library refresh event, hourly, and when triggered. Without
    /// `automatic`, only when triggered.
    pub fn spawn<T: Clone + Send + 'static>(
        self,
        mut events: broadcast::Receiver<T>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            // Let startup (and a first scan) settle; a click on "run"
            // meanwhile starts at once.
            let mut run = tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(60)) => self.automatic,
                () = self.state.wake.notified() => true,
            };
            loop {
                if run {
                    match self.run_pass().await {
                        Ok(0) => {}
                        Ok(n) => tracing::info!(videos = n, "trickplay pass finished"),
                        Err(e) => tracing::warn!(error = %e, "trickplay pass failed"),
                    }
                }
                tokio::select! {
                    r = events.recv() => {
                        if matches!(r, Err(broadcast::error::RecvError::Closed)) {
                            return;
                        }
                        run = self.automatic;
                    }
                    () = tokio::time::sleep(Duration::from_secs(3600)) => run = self.automatic,
                    () = self.state.wake.notified() => run = true,
                }
            }
        })
    }
}
