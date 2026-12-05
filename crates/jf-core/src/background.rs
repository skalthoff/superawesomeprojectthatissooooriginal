//! When background work may use the machine.
//!
//! Playback comes first. The server reports what is going on (who is
//! watching, who is listening, how many streams are being encoded) to a
//! [`Monitor`]; background jobs hold a [`Turn`] that says what they need
//! ([`Needs`]) and wait on it between chunks of work. A turn is given only
//! once the things a job needs have been free for a settling time (so the
//! gap between two episodes doesn't start a big job), and taken back the
//! moment they're needed again.
//!
//! Jobs that need the machine (GPU, disk, CPU or a quiet server) also share
//! one lane: one such job runs at a time, so the pool isn't read by three
//! scans at once at 2 AM.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Instant;

/// How long what a job needs must have been free before it starts or
/// resumes.
pub const SETTLE: Duration = Duration::from_secs(120);

/// What a background job uses heavily. A job with none of these is light:
/// it may run while people watch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Needs {
    /// The GPU: waits while any stream is being encoded.
    pub gpu: bool,
    /// Long reads from the media pool: waits while a video plays.
    pub disk: bool,
    /// Several cores for a long time: waits while any stream is encoded.
    pub cpu: bool,
    /// A quiet server (long database writes, `VACUUM`): waits while
    /// anything plays at all.
    pub quiet: bool,
}

impl Needs {
    pub const LIGHT: Self = Self {
        gpu: false,
        disk: false,
        cpu: false,
        quiet: false,
    };

    /// Whether the job needs the machine (and so the shared lane).
    #[must_use]
    pub fn heavy(self) -> bool {
        self.gpu || self.disk || self.cpu || self.quiet
    }
}

/// What the server is doing now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Activity {
    /// Videos playing (not paused).
    pub watching: usize,
    /// Songs and other audio playing (not paused).
    pub listening: usize,
    /// Streams being encoded (the transcoder's running jobs).
    pub encoding: usize,
}

/// Why a job can't have its turn now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blocker {
    /// A stream is being encoded (GPU and CPU jobs).
    Encoding,
    /// Someone is watching a video (disk jobs).
    Watching,
    /// Someone is playing anything (jobs that want a quiet server).
    Playing,
    /// It just got free; waiting to see that it stays so.
    Settling,
    /// Another background job has the lane.
    OtherJob,
}

impl Blocker {
    /// Shown on the dashboard after "paused" or "queued".
    #[must_use]
    pub fn describe(self) -> &'static str {
        match self {
            Self::Encoding => "a stream is transcoding",
            Self::Watching => "someone is watching",
            Self::Playing => "someone is playing something",
            Self::Settling => "waiting for things to stay quiet",
            Self::OtherJob => "another background job is running",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Snapshot {
    now: Activity,
    /// When each was last seen: `None` if never since startup.
    last_encoding: Option<Instant>,
    last_watching: Option<Instant>,
    last_playing: Option<Instant>,
}

/// What the server is doing, for background jobs. Cheap to clone.
#[derive(Clone)]
pub struct Monitor {
    tx: Arc<watch::Sender<Snapshot>>,
    lane: Arc<Semaphore>,
    settle: Duration,
}

impl Default for Monitor {
    fn default() -> Self {
        Self::with_settle(SETTLE)
    }
}

impl Monitor {
    #[must_use]
    pub fn with_settle(settle: Duration) -> Self {
        Self {
            tx: Arc::new(watch::channel(Snapshot::default()).0),
            lane: Arc::new(Semaphore::new(1)),
            settle,
        }
    }

    /// Report what's going on now. Cheap; call it whenever it may have
    /// changed (and every few seconds).
    pub fn report(&self, a: Activity) {
        let at = Instant::now();
        self.tx.send_modify(|s| {
            s.now = a;
            if a.encoding > 0 {
                s.last_encoding = Some(at);
            }
            if a.watching > 0 {
                s.last_watching = Some(at);
            }
            if a.watching + a.listening > 0 {
                s.last_playing = Some(at);
            }
        });
    }

    /// What's going on now.
    #[must_use]
    pub fn activity(&self) -> Activity {
        self.tx.borrow().now
    }

    /// A turn for a job that needs `needs`.
    #[must_use]
    pub fn turn(&self, needs: Needs) -> Turn {
        Turn {
            monitor: self.clone(),
            needs,
            forced: Arc::default(),
            state: Arc::default(),
        }
    }

    /// Whether no heavy job holds the lane.
    #[must_use]
    pub fn lane_free(&self) -> bool {
        self.lane.available_permits() > 0
    }

    /// Whether `needs` are free now, or why not (lane aside).
    #[must_use]
    pub fn blocker(&self, needs: Needs) -> Option<Blocker> {
        blocker_at(&self.tx.borrow(), needs, Instant::now(), self.settle)
    }

    /// Whether nothing has played for the settling time: the moment light
    /// jobs that can wait like best.
    #[must_use]
    pub fn quiet(&self) -> bool {
        self.blocker(Needs {
            quiet: true,
            ..Needs::LIGHT
        })
        .is_none()
    }

    /// When the settling time of whatever blocks `needs` runs out, if it's
    /// only settling.
    fn settles_at(&self, needs: Needs) -> Option<Instant> {
        let s = *self.tx.borrow();
        [
            (needs.gpu || needs.cpu, s.last_encoding),
            (needs.disk, s.last_watching),
            (needs.quiet, s.last_playing),
        ]
        .into_iter()
        .filter_map(|(wanted, last)| wanted.then_some(last).flatten())
        .map(|t| t + self.settle)
        .max()
    }
}

fn blocker_at(s: &Snapshot, needs: Needs, now: Instant, settle: Duration) -> Option<Blocker> {
    let a = s.now;
    if (needs.gpu || needs.cpu) && a.encoding > 0 {
        return Some(Blocker::Encoding);
    }
    if needs.disk && a.watching > 0 {
        return Some(Blocker::Watching);
    }
    if needs.quiet && a.watching + a.listening > 0 {
        return Some(Blocker::Playing);
    }
    let recent =
        |last: Option<Instant>| last.is_some_and(|t| now.saturating_duration_since(t) < settle);
    let settling = ((needs.gpu || needs.cpu) && recent(s.last_encoding))
        || (needs.disk && recent(s.last_watching))
        || (needs.quiet && recent(s.last_playing));
    settling.then_some(Blocker::Settling)
}

#[derive(Default)]
struct TurnState {
    /// Waiting for its turn: why.
    waiting: std::sync::Mutex<Option<Blocker>>,
    lane: std::sync::Mutex<Option<OwnedSemaphorePermit>>,
}

/// One job's claim on the machine. Clones share the claim.
#[derive(Clone)]
pub struct Turn {
    monitor: Monitor,
    needs: Needs,
    forced: Arc<AtomicBool>,
    state: Arc<TurnState>,
}

impl Turn {
    /// A turn that's always given (tests, and tools run by hand).
    #[must_use]
    pub fn always() -> Self {
        let t = Monitor::default().turn(Needs::LIGHT);
        t.force(true);
        t
    }

    #[must_use]
    pub fn needs(&self) -> Needs {
        self.needs
    }

    /// Run regardless of what's going on (someone pressed "run now").
    pub fn force(&self, on: bool) {
        self.forced.store(on, Ordering::Relaxed);
        if on {
            *self.state.waiting.lock().unwrap() = None;
        }
    }

    #[must_use]
    pub fn forced(&self) -> bool {
        self.forced.load(Ordering::Relaxed)
    }

    /// While waiting for the turn: why.
    #[must_use]
    pub fn waiting(&self) -> Option<Blocker> {
        *self.state.waiting.lock().unwrap()
    }

    /// Whether this turn holds the lane.
    #[must_use]
    pub fn has_lane(&self) -> bool {
        self.state.lane.lock().unwrap().is_some()
    }

    /// Why the job can't go on now, if it can't.
    #[must_use]
    pub fn blocker(&self) -> Option<Blocker> {
        if self.forced() {
            return None;
        }
        if let Some(b) = self.monitor.blocker(self.needs) {
            return Some(b);
        }
        (self.needs.heavy() && !self.has_lane() && !self.monitor.lane_free())
            .then_some(Blocker::OtherJob)
    }

    /// Take the lane now if it's free. Heavy jobs only; true if held.
    pub fn try_lane(&self) -> bool {
        if !self.needs.heavy() || self.forced() {
            return true;
        }
        let mut lane = self.state.lane.lock().unwrap();
        if lane.is_none() {
            *lane = self.monitor.lane.clone().try_acquire_owned().ok();
        }
        lane.is_some()
    }

    /// Give the lane back (the job is done for now).
    pub fn release(&self) {
        self.state.lane.lock().unwrap().take();
        *self.state.waiting.lock().unwrap() = None;
    }

    /// Wait until the job may go on: what it needs is free (and settled)
    /// and it holds the lane. Call it between chunks of work.
    pub async fn wait(&self) {
        let mut rx = self.monitor.tx.subscribe();
        loop {
            let blocked = self.monitor_blocker();
            let blocked = match blocked {
                None if self.try_lane() => {
                    *self.state.waiting.lock().unwrap() = None;
                    return;
                }
                None => Blocker::OtherJob,
                Some(b) => b,
            };
            *self.state.waiting.lock().unwrap() = Some(blocked);
            // Wake when the activity changes, when a settling time runs
            // out, and now and then for the lane.
            let until = self
                .monitor
                .settles_at(self.needs)
                .filter(|t| *t > Instant::now())
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(5))
                .min(Instant::now() + Duration::from_secs(5));
            tokio::select! {
                _ = rx.changed() => {}
                () = tokio::time::sleep_until(until) => {}
            }
        }
    }

    fn monitor_blocker(&self) -> Option<Blocker> {
        if self.forced() {
            None
        } else {
            self.monitor.blocker(self.needs)
        }
    }

    /// Resolves once the job should stop what it's doing: what it needs
    /// is wanted for playback. Never resolves for a forced or light job.
    /// Race work against it with `select!` to give way mid-chunk.
    pub async fn lost(&self) {
        let mut rx = self.monitor.tx.subscribe();
        loop {
            if !self.forced() {
                let s = *rx.borrow_and_update();
                // Settling doesn't take a turn back; only real use does.
                if let Some(b) = blocker_at(&s, self.needs, Instant::now(), Duration::ZERO) {
                    *self.state.waiting.lock().unwrap() = Some(b);
                    return;
                }
            }
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GPU: Needs = Needs {
        gpu: true,
        disk: false,
        cpu: false,
        quiet: false,
    };
    const DISK: Needs = Needs {
        gpu: false,
        disk: true,
        cpu: false,
        quiet: false,
    };

    #[tokio::test(start_paused = true)]
    async fn waits_for_playback_to_end_and_settle() {
        let m = Monitor::with_settle(Duration::from_secs(60));
        let t = m.turn(GPU);
        m.report(Activity {
            encoding: 1,
            ..Activity::default()
        });
        assert_eq!(t.blocker(), Some(Blocker::Encoding));
        m.report(Activity::default());
        assert_eq!(t.blocker(), Some(Blocker::Settling));
        let start = Instant::now();
        t.wait().await;
        assert!(start.elapsed() >= Duration::from_secs(59));
        assert!(t.has_lane());
    }

    #[tokio::test(start_paused = true)]
    async fn music_doesnt_stop_gpu_work_but_video_stops_disk_work() {
        let m = Monitor::with_settle(Duration::from_secs(60));
        m.report(Activity {
            listening: 1,
            ..Activity::default()
        });
        assert_eq!(m.blocker(GPU), None);
        assert_eq!(m.blocker(DISK), None);
        assert!(!m.quiet());
        m.report(Activity {
            watching: 1,
            ..Activity::default()
        });
        assert_eq!(m.blocker(GPU), None);
        assert_eq!(m.blocker(DISK), Some(Blocker::Watching));
    }

    #[tokio::test(start_paused = true)]
    async fn one_heavy_job_at_a_time() {
        let m = Monitor::with_settle(Duration::ZERO);
        let a = m.turn(GPU);
        let b = m.turn(DISK);
        a.wait().await;
        assert_eq!(b.blocker(), Some(Blocker::OtherJob));
        let light = m.turn(Needs::LIGHT);
        assert_eq!(light.blocker(), None);
        a.release();
        b.wait().await;
        assert!(b.has_lane());
    }

    #[tokio::test(start_paused = true)]
    async fn lost_fires_when_playback_starts() {
        let m = Monitor::with_settle(Duration::from_secs(60));
        let t = m.turn(GPU);
        t.wait().await;
        let lost = tokio::spawn({
            let t = t.clone();
            async move { t.lost().await }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!lost.is_finished());
        m.report(Activity {
            encoding: 1,
            ..Activity::default()
        });
        lost.await.unwrap();
        assert_eq!(t.waiting(), Some(Blocker::Encoding));
    }

    #[tokio::test(start_paused = true)]
    async fn forced_turns_ignore_everything() {
        let m = Monitor::default();
        m.report(Activity {
            encoding: 2,
            watching: 2,
            ..Activity::default()
        });
        let t = m.turn(GPU);
        t.force(true);
        assert_eq!(t.blocker(), None);
        t.wait().await;
    }
}
