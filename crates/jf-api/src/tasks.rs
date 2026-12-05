//! Scheduled tasks, as Jellyfin's dashboard shows and runs them: each task
//! has triggers (daily, weekly, every so often, at startup), can be started
//! and stopped by hand, reports progress, and remembers how its last run
//! ended. Triggers and last results are kept in the database, so interval
//! triggers count from the last run across restarts.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Datelike, Local, NaiveTime, Utc};
use jf_core::id::JfId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::state::AppState;

/// Where triggers and last results are stored.
const STORE_KEY: &str = "scheduled-tasks";
const TICKS_PER_SECOND: i64 = 10_000_000;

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

    /// When this trigger next fires, or `None` if it won't.
    fn next_fire(
        &self,
        now: DateTime<Utc>,
        last: Option<&TaskResult>,
        at_startup: bool,
    ) -> Option<DateTime<Utc>> {
        let ticks = |t: i64| chrono::Duration::microseconds(t / 10);
        match self.kind.as_str() {
            // A little after startup, so the server is serving first.
            "StartupTrigger" => at_startup.then(|| now + chrono::Duration::seconds(30)),
            "IntervalTrigger" => {
                let every = ticks(self.interval_ticks.filter(|t| *t > 0)?);
                let due = match last {
                    // Never run: in an hour, as Jellyfin does.
                    None => now + chrono::Duration::hours(1),
                    // An interval after the last run, but not in the past:
                    // a restart doesn't push the run back a whole interval.
                    Some(l) => (l.end_time_utc.max(l.start_time_utc) + every)
                        .max(now + chrono::Duration::minutes(1)),
                };
                Some(due.min(now + chrono::Duration::days(7)))
            }
            "DailyTrigger" => next_local(now, ticks(self.time_of_day_ticks?), None),
            "WeeklyTrigger" => {
                let day = weekday(self.day_of_week.as_deref()?)?;
                next_local(now, ticks(self.time_of_day_ticks?), Some(day))
            }
            _ => None,
        }
    }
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
}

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
    },
    TaskDef {
        key: "MoveTrickplayImages",
        id_seed: "TrickplayMoveImagesTask",
        name: "Migrate Trickplay Image Location",
        description: "Move trickplay files according to the library settings.",
        category: LIBRARY,
        // Runs when a library's SaveTrickplayWithMedia changes, and by hand.
        defaults: |_| Vec::new(),
    },
    TaskDef {
        key: "RefreshPeople",
        id_seed: "PeopleValidationTask",
        name: "Refresh People",
        description: "Updates metadata for actors and directors in your media library.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(7 * 24 * 3600))],
    },
    TaskDef {
        key: "RefreshChapterImages",
        id_seed: "ChapterImagesTask",
        name: "Extract Chapter Images",
        description: "Creates thumbnails for videos that have chapters.",
        category: LIBRARY,
        defaults: |_| {
            let mut t = Trigger::daily(2);
            t.max_runtime_ticks = Some(4 * 3600 * 10_000_000);
            vec![t]
        },
    },
    TaskDef {
        key: "KeyframeExtraction",
        id_seed: "KeyframeExtractionScheduledTask",
        name: "Keyframe Extractor",
        description: "Extracts keyframes from video files to create more precise HLS playlists. This task may run for a long time.",
        category: LIBRARY,
        defaults: |_| Vec::new(),
    },
    TaskDef {
        key: "TaskExtractMediaSegments",
        id_seed: "MediaSegmentExtractionTask",
        name: "Media Segment Scan",
        description: "Extracts or obtains media segments from MediaSegment enabled plugins.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(12 * 3600))],
    },
    TaskDef {
        key: "DownloadLyrics",
        id_seed: "LyricScheduledTask",
        name: "Download missing lyrics",
        description: "Downloads lyrics for songs",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
    },
    TaskDef {
        key: "DownloadSubtitles",
        id_seed: "SubtitleScheduledTask",
        name: "Download missing subtitles",
        description: "Searches the internet for missing subtitles based on metadata configuration.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
    },
    TaskDef {
        key: "AudioNormalization",
        id_seed: "AudioNormalizationTask",
        name: "Audio Normalization",
        description: "Scans files for audio normalization data.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
    },
    TaskDef {
        key: "RefreshPersonalMixes",
        id_seed: "JellyfinRsPersonalMixesTask",
        name: "Refresh personal music mixes",
        description: "Rebuilds each listener's My Mix, Daily Discovery and New Arrivals playlists. Runs only when EnablePersonalMixes is on.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::daily(5)],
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
        // Before the 05:00 personal mixes.
        defaults: |_| vec![Trigger::daily(3)],
    },
    TaskDef {
        key: "SyncStreamingLikes",
        id_seed: "JellyfinRsStreamingLikesTask",
        name: "Sync Spotify and Tidal likes",
        description: "Keeps each linked account's Spotify Liked Songs and Tidal collection in step with Jellyfin favourites, both ways.",
        category: LIBRARY,
        defaults: |_| vec![Trigger::every(Duration::from_secs(3600))],
    },
    TaskDef {
        key: "AnalyzeAudio",
        id_seed: "JellyfinRsAudioAnalysisTask",
        name: "Analyze how music sounds",
        description: "Computes an audio embedding for every track on the GPU while nothing is playing, for music recommendations. Runs only when EnableAudioAnalysis is on.",
        category: LIBRARY,
        // Overnight, while kenmore is idle; it waits whenever anyone plays.
        defaults: |_| {
            let mut t = Trigger::daily(1);
            t.max_runtime_ticks = Some(6 * 3600 * 10_000_000);
            vec![t]
        },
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
    },
    TaskDef {
        key: "DeleteCacheFiles",
        id_seed: "DeleteCacheFileTask",
        name: "Clean Cache Directory",
        description: "Deletes cache files no longer needed by the system.",
        category: MAINTENANCE,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
    },
    TaskDef {
        key: "CleanLogFiles",
        id_seed: "DeleteLogFileTask",
        name: "Clean Log Directory",
        description: "Deletes log files that are more than {0} days old.",
        category: MAINTENANCE,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
    },
    TaskDef {
        key: "OptimizeDatabaseTask",
        id_seed: "OptimizeDatabaseTask",
        name: "Optimize database",
        description: "Compacts database and truncates free space. Running this task after scanning the library or doing other changes that imply database modifications might improve performance.",
        category: MAINTENANCE,
        defaults: |_| vec![Trigger::every(Duration::from_secs(6 * 3600))],
    },
    TaskDef {
        key: "CleanActivityLog",
        id_seed: "CleanActivityLogTask",
        name: "Clean Activity Log",
        description: "Deletes activity log entries older than the configured age.",
        category: MAINTENANCE,
        defaults: |_| vec![Trigger::every(Duration::from_secs(24 * 3600))],
    },
    TaskDef {
        key: "CleanupUserDataTask",
        id_seed: "CleanupUserDataTask",
        name: "User data cleanup task",
        description: "Cleans all user data (Watch state, favorite status etc) from media that is no longer present for at least 90 days.",
        category: MAINTENANCE,
        // Jellyfin ships it without triggers; it only notes gone items
        // when run, so run it daily to start the 90-day clock.
        defaults: |_| vec![Trigger::daily(3)],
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
    started: DateTime<Utc>,
    progress: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct Slot {
    /// `None` until set by hand: the defaults apply.
    triggers: Option<Vec<Trigger>>,
    last: Option<TaskResult>,
    running: Option<Run>,
    /// When the task runs next, and the trigger that fires it.
    next: Option<Due>,
}

/// The next run: when, and the firing trigger's runtime limit.
#[derive(Clone, Copy)]
struct Due {
    at: DateTime<Utc>,
    limit: Option<Duration>,
}

/// What a running task can see and report through.
pub struct Ctx {
    pub state: AppState,
    progress: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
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
}

/// The scheduled tasks. Cheap to clone.
#[derive(Clone, Default)]
pub struct Tasks {
    slots: Arc<Mutex<HashMap<&'static str, Slot>>>,
    wake: Arc<tokio::sync::Notify>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Stored {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    triggers: Option<Vec<Trigger>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_execution_result: Option<TaskResult>,
}

impl Tasks {
    /// Load stored triggers and last results.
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
                        ..Slot::default()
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

    /// Whether a task is running now.
    #[must_use]
    pub fn is_running(&self, key: &str) -> bool {
        let slots = self.slots.lock().unwrap();
        task_def(key).is_some_and(|t| slots.get(t.key).is_some_and(|s| s.running.is_some()))
    }

    /// A task in Jellyfin's `TaskInfo` shape.
    fn task_info(&self, s: &AppState, t: &'static TaskDef, log_days: i64) -> Value {
        let triggers = self.task_triggers(s, t);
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
        let description = if t.key == "CleanLogFiles" {
            t.description.replace("{0}", &log_days.to_string())
        } else {
            t.description.to_owned()
        };
        let mut v = json!({
            "Name": t.name,
            "State": if running.is_some() || busy { "Running" } else { "Idle" },
            "Id": t.task_id(),
            "Key": t.key,
            "Category": t.category,
            "Description": description,
            "IsHidden": false,
            "Triggers": triggers,
        });
        let pct = running
            .map(|r| f64::from_bits(r.progress.load(Ordering::Relaxed)))
            .or(outside_pct);
        if running.is_some() || busy {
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
        let last = {
            let mut slots = self.slots.lock().unwrap();
            let slot = slots.entry(t.key).or_default();
            slot.triggers = Some(triggers.clone());
            slot.last.clone()
        };
        let next = next_due(&triggers, Utc::now(), last.as_ref(), false);
        if let Some(slot) = self.slots.lock().unwrap().get_mut(t.key)
            && slot.running.is_none()
        {
            slot.next = next;
        }
        self.persist(s).await;
        self.wake.notify_one();
        true
    }

    /// Start a task by id unless it's already running. False if there's no
    /// such task.
    pub fn start_by_id(&self, s: &AppState, id: &str) -> bool {
        match def_by_id(id) {
            Some(t) => {
                self.launch(s, t, None);
                true
            }
            None => false,
        }
    }

    /// Start a task by key (`RefreshLibrary`) unless it's already running.
    pub fn start_key(&self, s: &AppState, key: &str) {
        if let Some(t) = task_def(key) {
            self.launch(s, t, None);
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

    fn launch(&self, s: &AppState, t: &'static TaskDef, max_runtime: Option<Duration>) {
        let run = Run {
            started: Utc::now(),
            progress: Arc::new(AtomicU64::new(0f64.to_bits())),
            cancel: Arc::default(),
        };
        let ctx = Ctx {
            state: s.clone(),
            progress: run.progress.clone(),
            cancel: run.cancel.clone(),
        };
        let started = run.started;
        {
            let mut slots = self.slots.lock().unwrap();
            let slot = slots.entry(t.key).or_default();
            if slot.running.is_some() {
                return;
            }
            slot.running = Some(run);
            slot.next = None;
        }
        if let Some(limit) = max_runtime {
            let cancel = ctx.cancel.clone();
            tokio::spawn(async move {
                tokio::time::sleep(limit).await;
                cancel.store(true, Ordering::Relaxed);
            });
        }
        tracing::info!(task = t.name, "task started");
        let this = self.clone();
        let state = s.clone();
        tokio::spawn(async move {
            let cancel = ctx.cancel.clone();
            // A panic in a task fails the run instead of leaving it
            // "running" forever.
            let outcome = tokio::spawn(async move { run_task(t.key, &ctx).await }).await;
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
        let triggers = self.task_triggers(s, t);
        {
            let mut slots = self.slots.lock().unwrap();
            let slot = slots.entry(t.key).or_default();
            slot.running = None;
            slot.last = Some(result.clone());
            slot.next = next_due(&triggers, Utc::now(), Some(&result), false);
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

    /// Run tasks when their triggers fire, until the returned task is
    /// aborted.
    #[must_use]
    pub fn spawn_scheduler(&self, s: AppState) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        tokio::spawn(async move {
            let now = Utc::now();
            for t in TASKS {
                let triggers = this.task_triggers(&s, t);
                let mut slots = this.slots.lock().unwrap();
                let slot = slots.entry(t.key).or_default();
                slot.next = next_due(&triggers, now, slot.last.as_ref(), true);
            }
            loop {
                let now = Utc::now();
                let mut due = Vec::new();
                let mut soonest = now + chrono::Duration::minutes(1);
                {
                    let slots = this.slots.lock().unwrap();
                    for t in TASKS {
                        let Some(slot) = slots.get(t.key) else {
                            continue;
                        };
                        match slot.next {
                            Some(n) if n.at <= now && slot.running.is_none() => {
                                due.push((t, n.limit));
                            }
                            Some(n) => soonest = soonest.min(n.at),
                            None => {}
                        }
                    }
                }
                for (t, limit) in due {
                    this.launch(&s, t, limit);
                }
                let wait = (soonest - Utc::now())
                    .to_std()
                    .unwrap_or(Duration::from_secs(1))
                    .max(Duration::from_secs(1));
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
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
    at_startup: bool,
) -> Option<Due> {
    triggers
        .iter()
        .filter_map(|t| {
            Some(Due {
                at: t.next_fire(now, last, at_startup)?,
                // Only the trigger that fired limits the run.
                limit: t
                    .max_runtime_ticks
                    .filter(|r| *r > 0)
                    .map(|r| Duration::from_micros((r / 10) as u64)),
            })
        })
        .min_by_key(|d| d.at)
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

async fn run_task(key: &str, ctx: &Ctx) -> Result<(), String> {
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
        "TaskExtractMediaSegments" => crate::library_jobs::run_segment_scan(ctx).await,
        "DownloadLyrics" => crate::library_jobs::run_missing_lyrics(ctx).await,
        "DownloadSubtitles" => crate::library_jobs::run_missing_subtitles(ctx).await,
        "AudioNormalization" => crate::library_jobs::run_audio_normalization(ctx).await,
        "RefreshPersonalMixes" => crate::personal_mixes::run(ctx).await,
        "AnalyzeAudio" => crate::audio_analysis::run(ctx).await,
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

    #[test]
    fn interval_counts_from_the_last_run() {
        let t = Trigger::every(Duration::from_secs(6 * 3600));
        let now = at("2026-12-04T10:00:00Z");
        assert_eq!(
            t.next_fire(now, None, false),
            Some(at("2026-12-04T11:00:00Z"))
        );
        let last = TaskResult {
            start_time_utc: at("2026-12-04T08:00:00Z"),
            end_time_utc: at("2026-12-04T09:00:00Z"),
            status: "Completed".into(),
            name: String::new(),
            key: String::new(),
            id: String::new(),
            error_message: None,
            long_error_message: None,
        };
        // Ended an hour ago: six hours after that, not after now (so a
        // restart doesn't postpone it).
        assert_eq!(
            t.next_fire(now, Some(&last), false),
            Some(at("2026-12-04T15:00:00Z"))
        );
        // Overdue: a minute from now.
        let later = at("2026-12-05T10:00:00Z");
        assert_eq!(
            t.next_fire(later, Some(&last), false),
            Some(at("2026-12-05T10:01:00Z"))
        );
    }

    #[test]
    fn only_the_firing_trigger_limits_the_run() {
        let now = at("2026-12-04T10:00:00Z");
        let mut short = Trigger::startup();
        short.max_runtime_ticks = Some(600_000_000);
        let long = Trigger::every(Duration::from_secs(60));
        let d = next_due(&[short.clone(), long.clone()], now, None, true).unwrap();
        assert_eq!(d.limit, Some(Duration::from_secs(60)));
        let d = next_due(&[short, long], now, None, false).unwrap();
        assert_eq!(d.limit, None);
    }

    #[test]
    fn startup_fires_only_at_startup() {
        let t = Trigger::startup();
        let now = at("2026-12-04T10:00:00Z");
        assert!(t.next_fire(now, None, false).is_none());
        assert!(t.next_fire(now, None, true).is_some());
    }

    #[test]
    fn daily_and_weekly_are_in_the_future() {
        let now = Utc::now();
        let d = Trigger::daily(3).next_fire(now, None, false).unwrap();
        assert!(d > now && d <= now + chrono::Duration::days(1));
        let mut w = Trigger::daily(3);
        w.kind = "WeeklyTrigger".into();
        w.day_of_week = Some("Wednesday".into());
        let n = w.next_fire(now, None, false).unwrap();
        assert!(n > now && n <= now + chrono::Duration::days(8));
        assert_eq!(n.with_timezone(&Local).weekday(), chrono::Weekday::Wed);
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
