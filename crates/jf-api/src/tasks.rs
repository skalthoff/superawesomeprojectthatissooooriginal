//! Scheduled tasks, as Jellyfin's dashboard shows and runs them, run as an
//! opportunistic queue rather than at fixed times.
//!
//! Each task has Jellyfin's triggers, but they say when work is *wanted*,
//! not when it starts:
//!
//! - every so often (`IntervalTrigger`): wanted an interval after the last
//!   run;
//! - daily or weekly at a time (`DailyTrigger`, `WeeklyTrigger`): wanted
//!   done *by* that time, any time in the [`WINDOW`] before it (personal
//!   mixes fresh by 6 AM);
//! - at startup.
//!
//! Then the task's [`Class`] decides when it actually runs: light work
//! waits for a quiet moment (nothing played for two minutes) until its
//! deadline; heavy work (GPU, long disk reads, many cores, long database
//! writes) runs only while what it needs is free, one heavy task at a
//! time, and pauses between chunks the moment playback needs the machine
//! (see [`jf_core::background`]). Long tasks keep a checkpoint, so a
//! restart or a stop resumes where they were. "Run" on the dashboard
//! starts a task at once, and it doesn't pause.
//!
//! Triggers, last results and checkpoints are kept in the database.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Datelike, Local, NaiveTime, Utc};
use jf_core::background::{Blocker, Needs, Turn};
use jf_core::id::JfId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::state::AppState;

/// Where triggers and last results are stored.
const STORE_KEY: &str = "scheduled-tasks";
const TICKS_PER_SECOND: i64 = 10_000_000;

/// How long before a daily or weekly trigger's time the task may run.
pub const WINDOW: chrono::Duration = chrono::Duration::hours(8);

/// One trigger, in Jellyfin's `TaskTriggerInfo` shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Trigger {
    /// `DailyTrigger`, `WeeklyTrigger`, `IntervalTrigger` or `StartupTrigger`.
    #[serde(rename = "Type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_of_day_ticks: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ticks: Option<i64>,
    /// `Sunday` .. `Saturday`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_of_week: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runtime_ticks: Option<i64>,
}

/// When a trigger wants its task run: from `at`, and by `deadline`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Want {
    at: DateTime<Utc>,
    deadline: DateTime<Utc>,
}

impl Trigger {
    fn every(d: Duration) -> Self {
        Self {
            kind: "IntervalTrigger".into(),
            time_of_day_ticks: None,
            interval_ticks: Some(d.as_secs() as i64 * TICKS_PER_SECOND),
            day_of_week: None,
            max_runtime_ticks: None,
        }
    }

    fn daily(hour: u32) -> Self {
        Self {
            kind: "DailyTrigger".into(),
            time_of_day_ticks: Some(i64::from(hour) * 3600 * TICKS_PER_SECOND),
            interval_ticks: None,
            day_of_week: None,
            max_runtime_ticks: None,
        }
    }

    fn startup() -> Self {
        Self {
            kind: "StartupTrigger".into(),
            time_of_day_ticks: None,
            interval_ticks: None,
            day_of_week: None,
            max_runtime_ticks: None,
        }
    }

    /// When this trigger next wants the task run, given its last run and
    /// when the server started; `None` if it won't.
    fn want(
        &self,
        now: DateTime<Utc>,
        last: Option<&TaskResult>,
        booted: DateTime<Utc>,
    ) -> Option<Want> {
        let ticks = |t: i64| chrono::Duration::microseconds(t / 10);
        match self.kind.as_str() {
            // A little after startup, so the server is serving first; once
            // per start.
            "StartupTrigger" => {
                if last.is_some_and(|l| l.start_time_utc >= booted) {
                    return None;
                }
                let at = booted + chrono::Duration::seconds(30);
                Some(Want { at, deadline: at })
            }
            "IntervalTrigger" => {
                let every = ticks(self.interval_ticks.filter(|t| *t > 0)?);
                let at = match last {
                    // Never run: an hour after startup, as Jellyfin does.
                    None => booted + chrono::Duration::hours(1),
                    Some(l) => l.end_time_utc.max(l.start_time_utc) + every,
                };
                // Light work may wait for a quiet moment this long.
                let slack = (every / 4).min(chrono::Duration::hours(6));
                Some(Want {
                    at,
                    deadline: at + slack,
                })
            }
            "DailyTrigger" => by_time(
                now,
                last,
                booted,
                ticks(self.time_of_day_ticks?),
                None,
                chrono::Duration::days(1),
            ),
            "WeeklyTrigger" => {
                let day = weekday(self.day_of_week.as_deref()?)?;
                by_time(
                    now,
                    last,
                    booted,
                    ticks(self.time_of_day_ticks?),
                    Some(day),
                    chrono::Duration::days(7),
                )
            }
            _ => None,
        }
    }
}

/// A "done by this time" trigger: wanted in the [`WINDOW`] before each
/// occurrence, unless it already ran in that window. A run missed
/// altogether (also a first run, if a deadline went by since startup) is
/// wanted at once.
fn by_time(
    now: DateTime<Utc>,
    last: Option<&TaskResult>,
    booted: DateTime<Utc>,
    time_of_day: chrono::Duration,
    day: Option<chrono::Weekday>,
    period: chrono::Duration,
) -> Option<Want> {
    let next = next_local(now, time_of_day, day)?;
    let window = WINDOW.min(period);
    let open = next - window;
    let ran = last.map(|l| l.start_time_utc);
    if ran.is_some_and(|r| r >= open) {
        // Done for this one: the next.
        let after = next_local(next, time_of_day, day)?;
        return Some(Want {
            at: after - window,
            deadline: after,
        });
    }
    let missed = match ran {
        Some(r) => r < open - period,
        // Never run: the last deadline passed while the server was up.
        None => next - period > booted,
    };
    if now < open && missed {
        // The last window went by without a run.
        return Some(Want {
            at: open - period,
            deadline: next - period,
        });
    }
    Some(Want {
        at: open,
        deadline: next,
    })
}

fn weekday(name: &str) -> Option<chrono::Weekday> {
    name.parse().ok()
}

/// The next local time-of-day after `now`, on `day` if given.
fn next_local(
    now: DateTime<Utc>,
    time_of_day: chrono::Duration,
    day: Option<chrono::Weekday>,
) -> Option<DateTime<Utc>> {
    let secs = u32::try_from(time_of_day.num_seconds().rem_euclid(86_400)).ok()?;
    let time = NaiveTime::from_num_seconds_from_midnight_opt(secs, 0)?;
    let local = now.with_timezone(&Local);
    for offset in 0..=7 {
        let date = local.date_naive() + chrono::Duration::days(offset);
        if day.is_some_and(|d| date.weekday() != d) {
            continue;
        }
        let Some(at) = date.and_time(time).and_local_timezone(Local).earliest() else {
            continue;
        };
        if at > local {
            return Some(at.with_timezone(&Utc));
        }
    }
    None
}

/// How a run ended, in Jellyfin's `TaskResult` shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct TaskResult {
    pub start_time_utc: DateTime<Utc>,
    pub end_time_utc: DateTime<Utc>,
    /// `Completed`, `Failed`, `Cancelled` or `Aborted`.
    pub status: String,
    pub name: String,
    pub key: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_error_message: Option<String>,
}

impl TaskResult {
    fn result_dto(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        v["StartTimeUtc"] = crate::dto::jf_date(self.start_time_utc).into();
        v["EndTimeUtc"] = crate::dto::jf_date(self.end_time_utc).into();
        v
    }
}

/// What a task is.
pub struct TaskDef {
    pub key: &'static str,
    /// Hashed into the task's id (Jellyfin's class names, so ids are stable).
    id_seed: &'static str,
    pub name: &'static str,
    description: &'static str,
    category: &'static str,
    defaults: fn(&AppState) -> Vec<Trigger>,
    /// When it may run.
    class: Class,
    /// Tasks that should run first when both are wanted (until this one's
    /// deadline).
    after: &'static [&'static str],
}

/// How a task takes its turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Runs as soon as it's wanted, whatever is going on (library scans:
    /// a new episode should show up at once).
    Timely,
    /// Light work: waits for a quiet moment, but only until its deadline.
    Light,
    /// Needs the machine: runs only while what it needs is free, one heavy
    /// task at a time, pausing between chunks when playback needs it.
    Heavy(Needs),
    /// Hands its work to a background worker that takes its own turns
    /// (trickplay, intro detection); started like a heavy task.
    Delegated(Needs),
}

pub const GPU_DISK: Needs = Needs {
    gpu: true,
    disk: true,
    cpu: false,
    quiet: false,
};
pub const GPU_CPU: Needs = Needs {
    gpu: true,
    disk: false,
    cpu: true,
    quiet: false,
};
pub const CPU_DISK: Needs = Needs {
    gpu: false,
    disk: true,
    cpu: true,
    quiet: false,
};
pub const DISK: Needs = Needs {
    gpu: false,
    disk: true,
    cpu: false,
    quiet: false,
};
pub const QUIET: Needs = Needs {
    gpu: false,
    disk: false,
    cpu: false,
    quiet: true,
};
pub const QUIET_DISK: Needs = Needs {
    gpu: false,
    disk: true,
    cpu: false,
    quiet: true,
};

impl TaskDef {
    #[must_use]
    pub fn task_id(&self) -> String {
        JfId::for_item("", self.id_seed, false).to_n()
    }
}

const MAINTENANCE: &str = "Maintenance";
const LIBRARY: &str = "Library";

/// Every task this server runs.
pub static TASKS: &[TaskDef] = &[
    TaskDef {
        key: "RefreshLibrary",
        id_seed: "RefreshMediaLibraryTask",
        name: "Scan Media Library",
        description: "Scans your media library for new files and refreshes metadata.",
        category: LIBRARY,
        defaults: |s| {
            // As before tasks were configurable: at startup, then every
            // `scan_interval_minutes`.
            let m = s.config.scan_interval_minutes;
            if m == 0 {
                Vec::new()
            } else {
                vec![
                    Trigger::startup(),
                    Trigger::every(Duration::from_secs(m * 60)),
                ]
            }
        },
        // New files should show up at once; a scan mostly reads folders.
        class: Class::Timely,
        after: &[],
    },
    TaskDef {
        key: "RefreshTrickplayImages",
        id_seed: "TrickplayImagesTask",
        name: "Generate Trickplay Images",
        description: "Creates trickplay previews for videos in enabled libraries.",
        category: LIBRARY,
        // The worker also runs after every scan. With `[trickplay]
        // enabled = false` it only runs when asked.
        defaults: |s| {
            if s.config.trickplay.enabled {
                vec![Trigger::every(Duration::from_secs(3600))]
            } else {
                Vec::new()
            }
        },
        class: Class::Delegated(GPU_DISK),
        after: &[],
    },
    TaskDef {
        key: "MoveTrickplayImages",
        id_seed: "TrickplayMoveImagesTask",
        name: "Migrate Trickplay Image Location",
        description: "Move trickplay files according to the library settings.",
        category: LIBRARY,
        // Runs when a library's SaveTrickplayWithMedia changes, and by hand.
        defaults: |_| Vec::new(),
        class: Class::Heavy(DISK),
        after: &[],
    },
    TaskDef {
        key: "RefreshPeople",
        id_seed: "PeopleValidationTask",
        name: "Refresh People",
        description: "Updates metadata for actors and directors in your media library.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(7 * 24 * 3600))],
        // Long database writes.
        class: Class::Heavy(QUIET),
        after: &[],
    },
    TaskDef {
        key: "RefreshChapterImages",
        id_seed: "ChapterImagesTask",
        name: "Extract Chapter Images",
        description: "Creates thumbnails for videos that have chapters.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
        class: Class::Heavy(CPU_DISK),
        after: &[],
    },
    TaskDef {
        key: "KeyframeExtraction",
        id_seed: "KeyframeExtractionScheduledTask",
        name: "Keyframe Extractor",
        description: "Extracts keyframes from video files to create more precise HLS playlists. This task may run for a long time.",
        category: LIBRARY,
        defaults: |_| Vec::new(),
        class: Class::Heavy(DISK),
        after: &[],
    },
    TaskDef {
        key: "TaskExtractMediaSegments",
        id_seed: "MediaSegmentExtractionTask",
        name: "Media Segment Scan",
        description: "Extracts or obtains media segments from MediaSegment enabled plugins.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(12 * 3600))],
        class: Class::Delegated(CPU_DISK),
        after: &[],
    },
    TaskDef {
        key: "DownloadLyrics",
        id_seed: "LyricScheduledTask",
        name: "Download missing lyrics",
        description: "Downloads lyrics for songs",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
        class: Class::Light,
        after: &[],
    },
    TaskDef {
        key: "DownloadSubtitles",
        id_seed: "SubtitleScheduledTask",
        name: "Download missing subtitles",
        description: "Searches the internet for missing subtitles based on metadata configuration.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
        class: Class::Light,
        after: &[],
    },
    TaskDef {
        key: "AudioNormalization",
        id_seed: "AudioNormalizationTask",
        name: "Audio Normalization",
        description: "Scans files for audio normalization data.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
        class: Class::Heavy(CPU_DISK),
        after: &[],
    },
    TaskDef {
        key: "RefreshPersonalMixes",
        id_seed: "JellyfinRsPersonalMixesTask",
        name: "Refresh personal music mixes",
        description: "Rebuilds each listener's My Mix, Daily Discovery and New Arrivals playlists, ready by 6 AM. Runs only when EnablePersonalMixes is on.",
        category: LIBRARY,
        // Fresh by morning: some quiet moment in the night before 6 AM.
        defaults: |_| vec![Trigger::daily(6)],
        class: Class::Light,
        after: &["RefreshListenBrainz"],
    },
    TaskDef {
        key: "RefreshLyricsDump",
        id_seed: "JellyfinRsLrclibDumpTask",
        name: "Refresh LRCLIB lyrics database",
        description: "Downloads LRCLIB's newest database dump when there is one (tens of GB, to the [lrclib_dump] dir), then matches every song without lyrics against it. Runs only when [lrclib_dump] dir is set.",
        category: LIBRARY,
        // At startup too, so an interrupted download resumes.
        defaults: |s| {
            if s.config.lrclib_dump.dir.is_some() {
                vec![
                    Trigger::startup(),
                    Trigger::every(Duration::from_secs(7 * 24 * 3600)),
                ]
            } else {
                Vec::new()
            }
        },
    },
    TaskDef {
        key: "RefreshListenBrainz",
        id_seed: "JellyfinRsListenBrainzTask",
        name: "Refresh ListenBrainz music data",
        description: "Fetches similar artists and worldwide listening counts from ListenBrainz for the library's artists and songs (by MusicBrainz id), for music recommendations. Runs only when EnableListenBrainz is on.",
        category: LIBRARY,
        // Ahead of the personal mixes, which wait for it.
        defaults: |_| vec![Trigger::daily(4)],
        class: Class::Light,
        after: &[],
    },
    TaskDef {
        key: "SyncStreamingLikes",
        id_seed: "JellyfinRsStreamingLikesTask",
        name: "Sync Spotify and Tidal likes",
        description: "Keeps each linked account's Spotify Liked Songs and Tidal collection in step with Jellyfin favourites, both ways.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(3600))],
        // A few API calls per account: fine while people play.
        class: Class::Light,
        after: &[],
    },
    TaskDef {
        key: "AnalyzeAudio",
        id_seed: "JellyfinRsAudioAnalysisTask",
        name: "Analyze how music sounds",
        description: "Computes an audio embedding for every track on the GPU while nothing is being transcoded, for music recommendations. Pauses whenever a stream needs the GPU. Runs only when EnableAudioAnalysis is on.",
        category: LIBRARY,
        // Whenever the GPU is free; a run with nothing new is quick.
        defaults: |_| vec![Trigger::every(Duration::from_secs(3600))],
        class: Class::Heavy(GPU_CPU),
        after: &[],
    },
    TaskDef {
        key: "RebuildRecommendations",
        id_seed: "JellyfinRsRecommendationsTask",
        name: "Rebuild recommendations",
        description: "Takes new plays and library changes into recommendations. Skipped when nothing changed or while a library scan is running.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(3600))],
        class: Class::Light,
        after: &[],
    },
    TaskDef {
        key: "BackupServer",
        id_seed: "JellyfinRsNightlyBackupTask",
        name: "Back up the server",
        description: "Makes a database backup, ready by the configured backup hour, and deletes old nightly ones. Scheduled only when [backup] nightly is on.",
        category: MAINTENANCE,
        defaults: |s| {
            if s.config.backup.nightly {
                vec![Trigger::daily(s.config.backup.hour.min(23))]
            } else {
                Vec::new()
            }
        },
        class: Class::Heavy(QUIET_DISK),
        after: &[],
    },
    TaskDef {
        key: "DeleteTranscodeFiles",
        id_seed: "DeleteTranscodeFileTask",
        name: "Clean Transcode Directory",
        description: "Deletes transcode files more than one day old.",
        category: MAINTENANCE,
        defaults: |_| {
            vec![
                Trigger::startup(),
                Trigger::every(Duration::from_secs(24 * 3600)),
            ]
        },
        class: Class::Light,
        after: &[],
    },
    TaskDef {
        key: "DeleteCacheFiles",
        id_seed: "DeleteCacheFileTask",
        name: "Clean Cache Directory",
        description: "Deletes cache files no longer needed by the system.",
        category: MAINTENANCE,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
        class: Class::Light,
        after: &[],
    },
    TaskDef {
        key: "CleanLogFiles",
        id_seed: "DeleteLogFileTask",
        name: "Clean Log Directory",
        description: "Deletes log files that are more than {0} days old.",
        category: MAINTENANCE,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
        class: Class::Light,
        after: &[],
    },
    TaskDef {
        key: "OptimizeDatabaseTask",
        id_seed: "OptimizeDatabaseTask",
        name: "Optimize database",
        description: "Compacts database and truncates free space. Running this task after scanning the library or doing other changes that imply database modifications might improve performance.",
        category: MAINTENANCE,
        defaults: |_| vec![Trigger::every(Duration::from_secs(6 * 3600))],
        // VACUUM holds the database: never while anyone plays.
        class: Class::Heavy(QUIET),
        after: &[],
    },
    TaskDef {
        key: "CleanActivityLog",
        id_seed: "CleanActivityLogTask",
        name: "Clean Activity Log",
        description: "Deletes activity log entries older than the configured age.",
        category: MAINTENANCE,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
        class: Class::Light,
        after: &[],
    },
    TaskDef {
        key: "CleanupUserDataTask",
        id_seed: "CleanupUserDataTask",
        name: "User data cleanup task",
        description: "Cleans all user data (Watch state, favorite status etc) from media that is no longer present for at least 90 days.",
        category: MAINTENANCE,
        // Jellyfin ships it without triggers; it only notes gone items
        // when run, so run it daily to start the 90-day clock.
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
        class: Class::Heavy(QUIET),
        after: &[],
    },
];

fn task_def(key: &str) -> Option<&'static TaskDef> {
    TASKS.iter().find(|t| t.key.eq_ignore_ascii_case(key))
}

fn def_by_id(id: &str) -> Option<&'static TaskDef> {
    TASKS.iter().find(|t| t.task_id().eq_ignore_ascii_case(id))
}

/// A run in progress.
struct Run {
    progress: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    turn: Turn,
}

#[derive(Default)]
struct Slot {
    /// `None` until set by hand: the defaults apply.
    triggers: Option<Vec<Trigger>>,
    last: Option<TaskResult>,
    running: Option<Run>,
    /// Where a long task got to, so the next run resumes there.
    checkpoint: Option<Value>,
}

/// The next run: wanted from `at`, by `deadline`, and the wanting
/// trigger's runtime limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Due {
    at: DateTime<Utc>,
    deadline: DateTime<Utc>,
    limit: Option<Duration>,
}

/// What a running task can see and report through.
pub struct Ctx {
    pub state: AppState,
    progress: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    turn: Turn,
    tasks: Tasks,
    key: &'static str,
    saved: Mutex<Option<std::time::Instant>>,
}

impl Ctx {
    /// Report how far along the run is, 0 to 100.
    pub fn report_progress(&self, pct: f64) {
        self.progress
            .store(pct.clamp(0.0, 100.0).to_bits(), Ordering::Relaxed);
    }

    /// Whether the run was asked to stop.
    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Between chunks of work: wait while playback needs what this task
    /// uses (the dashboard shows it paused). False once the run should
    /// end (stopped, or out of time); save a checkpoint first.
    pub async fn pause_point(&self) -> bool {
        loop {
            if self.cancelled() {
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

    /// Run one chunk, giving way when playback needs the machine: `None`
    /// if it was dropped part way (do it again later).
    pub async fn unless_preempted<F: std::future::Future>(&self, work: F) -> Option<F::Output> {
        tokio::select! {
            r = work => Some(r),
            () = self.turn.lost() => None,
        }
    }

    /// The checkpoint the last run left, if it didn't finish.
    #[must_use]
    pub fn checkpoint<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        let v = self
            .tasks
            .slots
            .lock()
            .unwrap()
            .get(self.key)?
            .checkpoint
            .clone()?;
        serde_json::from_value(v).ok()
    }

    /// Note where the run got to. Written out now and then (and when the
    /// run ends); cleared when the run completes.
    pub async fn save_checkpoint<T: Serialize>(&self, at: &T) {
        let v = serde_json::to_value(at).ok();
        if let Some(slot) = self.tasks.slots.lock().unwrap().get_mut(self.key) {
            slot.checkpoint = v;
        }
        let due = {
            let mut saved = self.saved.lock().unwrap();
            let due = saved.is_none_or(|t| t.elapsed() >= Duration::from_secs(30));
            if due {
                *saved = Some(std::time::Instant::now());
            }
            due
        };
        if due {
            self.tasks.persist(&self.state).await;
        }
    }
}

/// Where a task stands in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    Idle,
    /// Wanted, waiting for its turn.
    Queued(Waiting),
    Running,
    /// Started, waiting for the machine.
    Paused(Blocker),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    /// Light work, waiting for nothing to play, until the deadline.
    Quiet(DateTime<Utc>),
    /// A task it runs after.
    Before(&'static str),
    On(Blocker),
    /// Nothing; it starts in a moment.
    Starting,
}

impl Standing {
    fn word(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Queued(_) => "Queued",
            Self::Running => "Running",
            Self::Paused(_) => "Paused",
        }
    }

    /// Why, for people.
    fn reason(self) -> Option<String> {
        match self {
            Self::Idle | Self::Running | Self::Queued(Waiting::Starting) => None,
            Self::Paused(b) | Self::Queued(Waiting::On(b)) => Some(b.describe().to_owned()),
            Self::Queued(Waiting::Quiet(by)) => Some(format!(
                "waiting for a quiet moment, by {} at the latest",
                by.with_timezone(&Local).format("%H:%M")
            )),
            Self::Queued(Waiting::Before(k)) => Some(format!(
                "waiting for {} to finish",
                task_def(k).map_or(k, |t| t.name)
            )),
        }
    }
}

/// The scheduled tasks. Cheap to clone.
#[derive(Clone)]
pub struct Tasks {
    slots: Arc<Mutex<HashMap<&'static str, Slot>>>,
    wake: Arc<tokio::sync::Notify>,
    /// When the server started (startup triggers, first interval runs).
    booted: Arc<Mutex<DateTime<Utc>>>,
}

impl Default for Tasks {
    fn default() -> Self {
        Self {
            slots: Arc::default(),
            wake: Arc::default(),
            booted: Arc::new(Mutex::new(Utc::now())),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Stored {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    triggers: Option<Vec<Trigger>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_execution_result: Option<TaskResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint: Option<Value>,
}

impl Tasks {
    /// Load stored triggers, last results and checkpoints.
    pub async fn load_tasks(db: &jf_db::Db) -> Self {
        let stored: HashMap<String, Stored> = match db.config_document(STORE_KEY).await {
            Ok(Some(v)) => serde_json::from_value(v).unwrap_or_default(),
            Ok(None) => HashMap::new(),
            Err(e) => {
                tracing::warn!(error = %e, "reading scheduled task settings");
                HashMap::new()
            }
        };
        let tasks = Self::default();
        {
            let mut slots = tasks.slots.lock().unwrap();
            for t in TASKS {
                let s = stored.get(t.key);
                slots.insert(
                    t.key,
                    Slot {
                        triggers: s.and_then(|s| s.triggers.clone()),
                        last: s.and_then(|s| s.last_execution_result.clone()),
                        checkpoint: s.and_then(|s| s.checkpoint.clone()),
                        running: None,
                    },
                );
            }
        }
        tasks
    }

    async fn persist(&self, s: &AppState) {
        let doc: HashMap<&str, Stored> = {
            let slots = self.slots.lock().unwrap();
            slots
                .iter()
                .map(|(k, v)| {
                    (
                        *k,
                        Stored {
                            triggers: v.triggers.clone(),
                            last_execution_result: v.last.clone(),
                            checkpoint: v.checkpoint.clone(),
                        },
                    )
                })
                .collect()
        };
        let doc = serde_json::to_value(doc).unwrap_or_default();
        if let Err(e) = s.db.save_config_document(STORE_KEY, &doc).await {
            tracing::warn!(error = %e, "saving scheduled task settings");
        }
    }

    fn task_triggers(&self, s: &AppState, t: &TaskDef) -> Vec<Trigger> {
        let slots = self.slots.lock().unwrap();
        slots
            .get(t.key)
            .and_then(|slot| slot.triggers.clone())
            .unwrap_or_else(|| (t.defaults)(s))
    }

    /// When a task is next wanted.
    fn due(&self, s: &AppState, t: &TaskDef, now: DateTime<Utc>) -> Option<Due> {
        let triggers = self.task_triggers(s, t);
        let last = self
            .slots
            .lock()
            .unwrap()
            .get(t.key)
            .and_then(|s| s.last.clone());
        let booted = *self.booted.lock().unwrap();
        next_due(&triggers, now, last.as_ref(), booted)
    }

    /// Tests: pretend the server started at `at`.
    #[doc(hidden)]
    pub fn set_started_for_tests(&self, at: DateTime<Utc>) {
        *self.booted.lock().unwrap() = at;
    }

    /// Whether a task is running now.
    #[must_use]
    pub fn is_running(&self, key: &str) -> bool {
        let slots = self.slots.lock().unwrap();
        task_def(key).is_some_and(|t| slots.get(t.key).is_some_and(|s| s.running.is_some()))
    }

    /// Whether `t` may start now, and if not, why.
    fn readiness(
        &self,
        s: &AppState,
        t: &'static TaskDef,
        due: Due,
        now: DateTime<Utc>,
    ) -> Result<(), Waiting> {
        let urgent = now >= due.deadline;
        if !urgent {
            for k in t.after {
                if let Some(before) = task_def(k)
                    && (self.is_running(k) || self.due(s, before, now).is_some_and(|d| d.at <= now))
                {
                    return Err(Waiting::Before(before.key));
                }
            }
        }
        match t.class {
            Class::Timely => Ok(()),
            Class::Light if urgent || s.background.quiet() => Ok(()),
            Class::Light => Err(Waiting::Quiet(due.deadline)),
            Class::Heavy(n) | Class::Delegated(n) => match s.background.blocker(n) {
                Some(b) => Err(Waiting::On(b)),
                None if !s.background.lane_free() => Err(Waiting::On(Blocker::OtherJob)),
                None => Ok(()),
            },
        }
    }

    fn standing(&self, s: &AppState, t: &'static TaskDef) -> Standing {
        let running = {
            let slots = self.slots.lock().unwrap();
            slots
                .get(t.key)
                .and_then(|s| s.running.as_ref())
                .map(|r| r.turn.waiting())
        };
        let delegated = match t.key {
            "RefreshTrickplayImages" => s.trickplay.waiting(),
            "TaskExtractMediaSegments" => s.segments_turn.waiting(),
            _ => None,
        };
        match running {
            Some(w) => match w.or(delegated) {
                Some(b) => Standing::Paused(b),
                None => Standing::Running,
            },
            None => {
                let now = Utc::now();
                match self.due(s, t, now) {
                    Some(d) if d.at <= now => match self.readiness(s, t, d, now) {
                        Ok(()) => Standing::Queued(Waiting::Starting),
                        Err(w) => Standing::Queued(w),
                    },
                    _ => Standing::Idle,
                }
            }
        }
    }

    /// A task in Jellyfin's `TaskInfo` shape, plus where it stands in the
    /// queue. Jellyfin Web shows only `Idle` and `Running` (anything else
    /// as "Stopping") and the name, so paused and queued tasks say so in
    /// their name.
    fn task_info(&self, s: &AppState, t: &'static TaskDef, log_days: i64) -> Value {
        let triggers = self.task_triggers(s, t);
        let standing = self.standing(s, t);
        let slots = self.slots.lock().unwrap();
        let slot = slots.get(t.key);
        let running = slot.and_then(|s| s.running.as_ref());
        // Work started outside the task (a scan Sonarr asked for, the
        // trickplay worker's own passes) shows as running too.
        let (busy, outside_pct) = match t.key {
            "RefreshLibrary" => (s.refresher.any_running(), None),
            "RefreshTrickplayImages" => {
                let p = s.trickplay.progress();
                (p.running, p.percent)
            }
            _ => (false, None),
        };
        let standing = match standing {
            Standing::Idle | Standing::Queued(_) if busy => match s.trickplay.waiting() {
                Some(b) if t.key == "RefreshTrickplayImages" => Standing::Paused(b),
                _ => Standing::Running,
            },
            other => other,
        };
        let description = if t.key == "CleanLogFiles" {
            t.description.replace("{0}", &log_days.to_string())
        } else {
            t.description.to_owned()
        };
        let name = match standing {
            Standing::Paused(b) => format!("{} (paused: {})", t.name, b.describe()),
            Standing::Queued(_) => format!("{} (queued)", t.name),
            _ => t.name.to_owned(),
        };
        let active = matches!(standing, Standing::Running | Standing::Paused(_));
        let mut v = json!({
            "Name": name,
            "State": if active { "Running" } else { "Idle" },
            "Id": t.task_id(),
            "Key": t.key,
            "Category": t.category,
            "Description": description,
            "IsHidden": false,
            "Triggers": triggers,
            "QueueState": standing.word(),
        });
        if let Some(r) = standing.reason() {
            v["QueueReason"] = r.into();
        }
        let pct = running
            .map(|r| f64::from_bits(r.progress.load(Ordering::Relaxed)))
            .or(outside_pct);
        if active {
            v["CurrentProgressPercentage"] = pct.map_or(Value::Null, Value::from);
        }
        if let Some(last) = slot.and_then(|s| s.last.as_ref()) {
            v["LastExecutionResult"] = last.result_dto();
        }
        v
    }

    /// Every task, as `GET /ScheduledTasks` lists them.
    pub async fn infos(&self, s: &AppState) -> Vec<Value> {
        let days = log_days(s).await;
        TASKS.iter().map(|t| self.task_info(s, t, days)).collect()
    }

    /// One task by id.
    pub async fn info_by_id(&self, s: &AppState, id: &str) -> Option<Value> {
        let days = log_days(s).await;
        def_by_id(id).map(|t| self.task_info(s, t, days))
    }

    /// Replace a task's triggers. False if there's no such task.
    pub async fn replace_triggers(&self, s: &AppState, id: &str, triggers: Vec<Trigger>) -> bool {
        let Some(t) = def_by_id(id) else {
            return false;
        };
        self.slots
            .lock()
            .unwrap()
            .entry(t.key)
            .or_default()
            .triggers = Some(triggers);
        self.persist(s).await;
        self.wake.notify_one();
        true
    }

    /// Start a task by id now (the dashboard's "run"): it doesn't wait for
    /// a quiet moment and doesn't pause. False if there's no such task.
    pub fn start_by_id(&self, s: &AppState, id: &str) -> bool {
        match def_by_id(id) {
            Some(t) => {
                self.launch(s, t, None, true);
                true
            }
            None => false,
        }
    }

    /// Start a task by key (`RefreshLibrary`) now, unless it's already
    /// running.
    pub fn start_key(&self, s: &AppState, key: &str) {
        if let Some(t) = task_def(key) {
            self.launch(s, t, None, true);
        }
    }

    /// Ask a running task to stop. False if there's no such task.
    pub fn stop_by_id(&self, s: &AppState, id: &str) -> bool {
        let Some(t) = def_by_id(id) else {
            return false;
        };
        if let Some(r) = self
            .slots
            .lock()
            .unwrap()
            .get(t.key)
            .and_then(|s| s.running.as_ref())
        {
            r.cancel.store(true, Ordering::Relaxed);
        }
        // Work the task didn't start can be stopped too.
        if t.key == "RefreshTrickplayImages" {
            s.trickplay.stop();
        }
        true
    }

    fn launch(
        &self,
        s: &AppState,
        t: &'static TaskDef,
        max_runtime: Option<Duration>,
        forced: bool,
    ) {
        // Delegated tasks' workers take their own turns.
        let turn = match t.class {
            Class::Heavy(n) => s.background.turn(n),
            _ => s.background.turn(Needs::LIGHT),
        };
        if forced {
            turn.force(true);
        } else if !turn.try_lane() {
            // Another heavy task got there first.
            return;
        }
        let run = Run {
            progress: Arc::new(AtomicU64::new(0f64.to_bits())),
            cancel: Arc::default(),
            turn: turn.clone(),
        };
        let ctx = Ctx {
            state: s.clone(),
            progress: run.progress.clone(),
            cancel: run.cancel.clone(),
            turn,
            tasks: self.clone(),
            key: t.key,
            saved: Mutex::default(),
        };
        let started = Utc::now();
        {
            let mut slots = self.slots.lock().unwrap();
            let slot = slots.entry(t.key).or_default();
            if slot.running.is_some() {
                return;
            }
            slot.running = Some(run);
        }
        if let Some(limit) = max_runtime {
            let cancel = ctx.cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(limit).await;
                cancel.store(true, Ordering::Relaxed);
            });
        }
        tracing::info!(task = t.name, forced, "task started");
        let this = self.clone();
        let state = s.clone();
        tokio::spawn(async move {
            let cancel = ctx.cancel.clone();
            // A panic in a task fails the run instead of leaving it
            // "running" forever.
            let outcome = tokio::spawn(async move {
                let r = run_task(t.key, &ctx, forced).await;
                ctx.turn.release();
                r
            })
            .await;
            let (status, error) = match outcome {
                Ok(Ok(())) if cancel.load(Ordering::Relaxed) => ("Cancelled", None),
                Ok(Ok(())) => ("Completed", None),
                Ok(Err(e)) => ("Failed", Some(e)),
                Err(e) => ("Failed", Some(format!("the task crashed: {e}"))),
            };
            let result = TaskResult {
                start_time_utc: started,
                end_time_utc: Utc::now(),
                status: status.into(),
                name: t.name.into(),
                key: t.key.into(),
                id: t.task_id(),
                error_message: error.clone(),
                long_error_message: error,
            };
            this.run_finished(&state, t, result).await;
        });
    }

    async fn run_finished(&self, s: &AppState, t: &'static TaskDef, result: TaskResult) {
        let elapsed = result.end_time_utc - result.start_time_utc;
        match &result.error_message {
            Some(e) => tracing::error!(task = t.name, error = %e, "task failed"),
            None => tracing::info!(
                task = t.name,
                status = %result.status,
                seconds = elapsed.num_seconds(),
                "task ended"
            ),
        }
        {
            let mut slots = self.slots.lock().unwrap();
            let slot = slots.entry(t.key).or_default();
            slot.running = None;
            // A finished run starts over next time; a stopped one resumes.
            if result.status == "Completed" {
                slot.checkpoint = None;
            }
            slot.last = Some(result.clone());
        }
        self.persist(s).await;
        s.hub
            .send_to_admins(&crate::hub::message(
                "ScheduledTaskEnded",
                result.result_dto(),
            ))
            .await;
        if result.status == "Failed" {
            crate::activity::record_activity(
                s,
                jf_db::NewActivity {
                    name: format!("{} failed", t.name),
                    kind: "TaskFailed".into(),
                    severity: Some("Error".into()),
                    overview: result.error_message.clone(),
                    short_overview: Some(format!("Duration: {}", hms(elapsed))),
                    ..jf_db::NewActivity::default()
                },
            )
            .await;
        }
        self.wake.notify_one();
    }

    /// Start one round of wanted tasks that may run now: every light or
    /// timely one, and the most pressing heavy one if the lane is free.
    fn start_ready(&self, s: &AppState) {
        let now = Utc::now();
        let mut heavy: Vec<(&'static TaskDef, Due)> = Vec::new();
        for t in TASKS {
            if self.is_running(t.key) {
                continue;
            }
            let Some(due) = self.due(s, t, now) else {
                continue;
            };
            if due.at > now || self.readiness(s, t, due, now).is_err() {
                continue;
            }
            match t.class {
                Class::Timely | Class::Light => self.launch(s, t, due.limit, false),
                Class::Heavy(_) | Class::Delegated(_) => heavy.push((t, due)),
            }
        }
        // The nearest deadline first, then the longest wanted.
        heavy.sort_by_key(|(_, d)| (d.deadline, d.at));
        if let Some((t, due)) = heavy.first() {
            self.launch(s, t, due.limit, false);
        }
    }

    /// Run tasks as they're wanted and the machine allows, until the
    /// returned task is aborted.
    #[must_use]
    pub fn spawn_scheduler(&self, s: AppState) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                this.start_ready(&s);
                // What's playing changes all the time; look again often.
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(5)) => {}
                    () = this.wake.notified() => {}
                }
            }
        })
    }
}

fn next_due(
    triggers: &[Trigger],
    now: DateTime<Utc>,
    last: Option<&TaskResult>,
    booted: DateTime<Utc>,
) -> Option<Due> {
    triggers
        .iter()
        .filter_map(|t| {
            let w = t.want(now, last, booted)?;
            Some(Due {
                at: w.at,
                deadline: w.deadline,
                // Only the trigger that wants the run limits it.
                limit: t
                    .max_runtime_ticks
                    .filter(|r| *r > 0)
                    .map(|r| Duration::from_micros((r / 10) as u64)),
            })
        })
        .min_by_key(|d| (d.at, d.deadline))
}

/// Forces a worker's turn for as long as it's held.
pub(crate) struct ForcedTurn(Turn);

impl ForcedTurn {
    pub(crate) fn new(t: &Turn) -> Self {
        t.force(true);
        Self(t.clone())
    }
}

impl Drop for ForcedTurn {
    fn drop(&mut self) {
        self.0.force(false);
    }
}

fn hms(d: chrono::Duration) -> String {
    let s = d.num_seconds().max(0);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// `LogFileRetentionDays`, at least one.
async fn log_days(s: &AppState) -> i64 {
    crate::routes::admin::server_setting_i64(s, "LogFileRetentionDays", 3)
        .await
        .max(1)
}

async fn run_task(key: &str, ctx: &Ctx, forced: bool) -> Result<(), String> {
    let s = &ctx.state;
    match key {
        "RefreshLibrary" => {
            let results = s
                .refresher
                .refresh_all_with(|| ctx.cancelled(), |p| ctx.report_progress(p))
                .await;
            let failed: Vec<String> = results
                .into_iter()
                .filter_map(|(lib, r)| match r {
                    Err(jf_service::RefreshError::AlreadyRunning(_)) | Ok(_) => None,
                    Err(e) => Some(format!("{lib}: {e}")),
                })
                .collect();
            if failed.is_empty() {
                Ok(())
            } else {
                Err(failed.join("; "))
            }
        }
        "RefreshTrickplayImages" => {
            // The worker takes its own turns; "run" makes it go at once.
            let _forced = forced.then(|| ForcedTurn::new(s.trickplay.turn()));
            s.trickplay.trigger();
            // The worker picks the request up on its own task.
            let mut seen = false;
            for _ in 0..10 {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if s.trickplay.progress().running {
                    seen = true;
                    break;
                }
            }
            while seen && s.trickplay.progress().running {
                if ctx.cancelled() {
                    s.trickplay.stop();
                }
                if let Some(p) = s.trickplay.progress().percent {
                    ctx.report_progress(p);
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Ok(())
        }
        "MoveTrickplayImages" => {
            let moved = s.trickplay.move_pass().await.map_err(|e| e.to_string())?;
            tracing::info!(moved, "trickplay tile sets moved");
            Ok(())
        }
        "RefreshPeople" => crate::library_jobs::run_people_refresh(ctx).await,
        "RefreshChapterImages" => crate::library_jobs::run_chapter_images(ctx).await,
        "KeyframeExtraction" => crate::library_jobs::run_keyframe_extraction(ctx).await,
        "TaskExtractMediaSegments" => {
            let _forced = forced.then(|| ForcedTurn::new(&s.segments_turn));
            crate::library_jobs::run_segment_scan(ctx).await
        }
        "DownloadLyrics" => crate::library_jobs::run_missing_lyrics(ctx).await,
        "DownloadSubtitles" => crate::library_jobs::run_missing_subtitles(ctx).await,
        "AudioNormalization" => crate::library_jobs::run_audio_normalization(ctx).await,
        "RefreshPersonalMixes" => crate::personal_mixes::run(ctx).await,
        "AnalyzeAudio" => crate::audio_analysis::run(ctx).await,
        "RebuildRecommendations" => {
            if s.refresher.any_running() {
                // Once the scan is done is soon enough.
                tracing::debug!("recommendations wait for the library scan");
                return Ok(());
            }
            s.recommender.refresh().await.map_err(|e| e.to_string())?;
            Ok(())
        }
        "BackupServer" => {
            s.backups
                .create(&s.db, crate::backup::Options::default(), true)
                .await
                .map_err(|e| e.to_string())?;
            s.backups.prune(s.config.backup.keep).await;
            Ok(())
        }
        "RefreshListenBrainz" => crate::listenbrainz::run(ctx).await,
        "RefreshLyricsDump" => crate::lyrics_dump::run_refresh(ctx).await,
        "SyncStreamingLikes" => crate::streaming_sync::run(ctx).await,
        "DeleteTranscodeFiles" => {
            // Transcoded segments are a deliberate cache (fast restarts and
            // seeks); keep it to its size budget rather than emptying it.
            let freed = s.transcoder.evict().await;
            tracing::info!(freed_bytes = freed, "transcode cache trimmed");
            Ok(())
        }
        "DeleteCacheFiles" => {
            let root = s.config.cache_dir.clone();
            let cancel = ctx.cancel.clone();
            let n = tokio::task::spawn_blocking(move || {
                crate::housekeeping::delete_older_than(
                    &root,
                    Duration::from_secs(30 * 86_400),
                    // Kept: the transcode cache (trimmed by its own task)
                    // and audio fingerprints, which are slow to remake.
                    &["transcode", "fingerprints"],
                    &cancel,
                )
            })
            .await
            .map_err(|e| e.to_string())?;
            tracing::info!(deleted = n, "old cache files deleted");
            Ok(())
        }
        "CleanLogFiles" => {
            let days = log_days(s).await;
            let dir = s.config.log_dir();
            let cancel = ctx.cancel.clone();
            let n = tokio::task::spawn_blocking(move || {
                crate::housekeeping::delete_older_than(
                    &dir,
                    Duration::from_secs(days as u64 * 86_400),
                    &[],
                    &cancel,
                )
            })
            .await
            .map_err(|e| e.to_string())?;
            tracing::info!(deleted = n, days, "old log files deleted");
            Ok(())
        }
        "OptimizeDatabaseTask" => s.db.optimize().await.map_err(|e| e.to_string()),
        "CleanActivityLog" => {
            let days =
                crate::routes::admin::server_setting_i64(s, "ActivityLogRetentionDays", 30).await;
            // Jellyfin treats an unset or zero retention as "keep".
            if days <= 0 {
                return Ok(());
            }
            let n =
                s.db.delete_activity_before(Utc::now() - chrono::Duration::days(days))
                    .await
                    .map_err(|e| e.to_string())?;
            tracing::info!(deleted = n, days, "old activity log entries deleted");
            Ok(())
        }
        "CleanupUserDataTask" => {
            let (gone, deleted) =
                s.db.clean_detached_user_data(Utc::now() - chrono::Duration::days(90))
                    .await
                    .map_err(|e| e.to_string())?;
            tracing::info!(
                items_gone = gone,
                rows_deleted = deleted,
                "user data of removed items checked"
            );
            Ok(())
        }
        other => Err(format!("unknown task {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    fn ran(start: DateTime<Utc>, end: DateTime<Utc>) -> TaskResult {
        TaskResult {
            start_time_utc: start,
            end_time_utc: end,
            status: "Completed".into(),
            name: String::new(),
            key: String::new(),
            id: String::new(),
            error_message: None,
            long_error_message: None,
        }
    }

    #[test]
    fn interval_counts_from_the_last_run() {
        let t = Trigger::every(Duration::from_secs(8 * 3600));
        let booted = at("2026-12-04T09:30:00Z");
        let now = at("2026-12-04T10:00:00Z");
        // Never run: an hour after startup, however often it's asked.
        let w = t.want(now, None, booted).unwrap();
        assert_eq!(w.at, at("2026-12-04T10:30:00Z"));
        assert_eq!(
            t.want(now + chrono::Duration::minutes(20), None, booted),
            Some(w)
        );
        // Ended at 09:00: wanted from 17:00, and light work may wait for a
        // quiet moment for a quarter of the interval.
        let last = ran(at("2026-12-04T08:00:00Z"), at("2026-12-04T09:00:00Z"));
        let w = t.want(now, Some(&last), booted).unwrap();
        assert_eq!(w.at, at("2026-12-04T17:00:00Z"));
        assert_eq!(w.deadline, at("2026-12-04T19:00:00Z"));
    }

    #[test]
    fn light_work_waits_at_most_six_hours() {
        let t = Trigger::every(Duration::from_secs(7 * 24 * 3600));
        let last = ran(at("2026-12-01T00:00:00Z"), at("2026-12-01T00:00:00Z"));
        let w = t.want(
            at("2026-12-04T00:00:00Z"),
            Some(&last),
            at("2026-12-01T00:00:00Z"),
        );
        let w = w.unwrap();
        assert_eq!(w.deadline - w.at, chrono::Duration::hours(6));
    }

    #[test]
    fn only_the_wanting_trigger_limits_the_run() {
        let booted = at("2026-12-04T10:00:00Z");
        let mut short = Trigger::startup();
        short.max_runtime_ticks = Some(600_000_000);
        let long = Trigger::every(Duration::from_secs(60));
        let d = next_due(&[short.clone(), long.clone()], booted, None, booted).unwrap();
        assert_eq!(d.limit, Some(Duration::from_secs(60)));
        // Once it ran after startup, the interval wants it next.
        let last = ran(booted, booted + chrono::Duration::minutes(1));
        let d = next_due(&[short, long], booted, Some(&last), booted).unwrap();
        assert_eq!(d.limit, None);
    }

    #[test]
    fn startup_once_per_start() {
        let t = Trigger::startup();
        let booted = at("2026-12-04T10:00:00Z");
        let now = at("2026-12-04T11:00:00Z");
        let before = ran(at("2026-12-03T10:00:00Z"), at("2026-12-03T10:01:00Z"));
        assert_eq!(
            t.want(now, Some(&before), booted).map(|w| w.at),
            Some(booted + chrono::Duration::seconds(30))
        );
        let after = ran(at("2026-12-04T10:00:30Z"), at("2026-12-04T10:01:00Z"));
        assert!(t.want(now, Some(&after), booted).is_none());
    }

    #[test]
    fn daily_means_done_by_that_time() {
        let t = Trigger::daily(6);
        let now = Utc::now();
        let next = next_local(now, chrono::Duration::hours(6), None).unwrap();
        let open = next - WINDOW;
        // Not run yet: wanted in the window before 06:00, done by 06:00.
        let w = t.want(now, None, now).unwrap();
        assert_eq!((w.at, w.deadline), (open, next));
        // Ran in this window: the next day's.
        let last = ran(
            open + chrono::Duration::minutes(5),
            open + chrono::Duration::minutes(6),
        );
        let w = t.want(now, Some(&last), now).unwrap();
        assert_eq!(
            w.deadline,
            next_local(next, chrono::Duration::hours(6), None).unwrap()
        );
        // Missed a whole window (busy every night): wanted at once, overdue.
        let last = ran(
            open - chrono::Duration::days(3),
            open - chrono::Duration::days(3),
        );
        let w = t.want(now, Some(&last), now).unwrap();
        assert!(w.at <= now);
        if now < open {
            assert!(w.deadline <= now);
        }
    }

    #[test]
    fn a_first_run_that_missed_its_deadline_stays_wanted() {
        let t = Trigger::daily(6);
        let now = Utc::now();
        let next = next_local(now, chrono::Duration::hours(6), None).unwrap();
        let open = next - WINDOW;
        if now >= open {
            // In the window: wanted now either way.
            return;
        }
        // Up since before the last 06:00 and never ran: overdue.
        let booted = next - chrono::Duration::days(1) - chrono::Duration::hours(1);
        let w = t.want(now, None, booted).unwrap();
        assert!(w.at <= now && w.deadline <= now);
        // Started after it: tonight's window.
        let w = t.want(now, None, now).unwrap();
        assert_eq!((w.at, w.deadline), (open, next));
    }

    #[test]
    fn weekly_is_on_its_day() {
        let now = Utc::now();
        let mut w = Trigger::daily(3);
        w.kind = "WeeklyTrigger".into();
        w.day_of_week = Some("Wednesday".into());
        let want = w.want(now, None, now).unwrap();
        assert!(want.deadline > now && want.deadline <= now + chrono::Duration::days(8));
        assert_eq!(
            want.deadline.with_timezone(&Local).weekday(),
            chrono::Weekday::Wed
        );
        assert_eq!(want.deadline - want.at, WINDOW);
    }

    #[test]
    fn heavy_tasks_say_what_they_need() {
        let heavy = |k| matches!(task_def(k).unwrap().class, Class::Heavy(n) | Class::Delegated(n) if n.heavy());
        for k in [
            "AnalyzeAudio",
            "RefreshTrickplayImages",
            "KeyframeExtraction",
            "OptimizeDatabaseTask",
            "BackupServer",
        ] {
            assert!(heavy(k), "{k}");
        }
        assert_eq!(task_def("RefreshLibrary").unwrap().class, Class::Timely);
        assert_eq!(
            task_def("RefreshPersonalMixes").unwrap().after,
            ["RefreshListenBrainz"]
        );
        // Every `after` names a task.
        for t in TASKS {
            for k in t.after {
                assert!(task_def(k).is_some(), "{k}");
            }
        }
    }

    #[test]
    fn triggers_round_trip_in_jellyfin_shape() {
        let v = json!([{ "Type": "WeeklyTrigger", "TimeOfDayTicks": 36_000_000_000i64,
                         "DayOfWeek": "Monday", "MaxRuntimeTicks": 72_000_000_000i64 }]);
        let t: Vec<Trigger> = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&t).unwrap(), v);
    }

    #[test]
    fn ids_are_stable() {
        // The scan and trickplay ids existed before the task runner.
        assert_eq!(
            task_def("RefreshLibrary").unwrap().task_id(),
            JfId::for_item("", "RefreshMediaLibraryTask", false).to_n()
        );
        assert!(def_by_id(&task_def("CleanActivityLog").unwrap().task_id()).is_some());
    }
}
