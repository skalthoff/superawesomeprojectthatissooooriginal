//! Phone downloads: when a phone app downloads a film or episode, it gets
//! a small copy (AV1 720p on kenmore's Arc, see `jf_transcode::copies`)
//! instead of the original file.
//!
//! The apps download through the plain file endpoints and know nothing of
//! this. Jellyfin for Android fetches `/Items/{id}/Download` and retries a
//! failed download by itself (WorkManager, with growing waits); Findroid
//! hands `/Videos/{id}/stream?static=true` to Android's download manager,
//! which retries a 503 after its `Retry-After`. So the first request
//! queues the encode and answers 503 with a time estimate, and a retry
//! after the copy is ready gets the file.
//!
//! When the Android app queues downloads it first fetches all the items
//! at once (`/Items?Ids=..&Fields=MediaSources,Path`); those are queued
//! right away, so a season encodes back to back while the first episode
//! is waited for.
//!
//! Jellyfin for iOS saves whatever it is sent, errors included, so it
//! can't be asked to come back. With its "transcoded downloads" setting on
//! it asks `PlaybackInfo` first (with HLS taken out of its profile) and
//! downloads the `TranscodingUrl`; that points at the copy, which is
//! started at once and sent as it is written (fragmented MP4).
//!
//! The queue is in memory: after a restart, the apps' retries queue their
//! copies again. Encodes run one at a time, in one of the GPU's slots.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use axum::body::Bytes;
use jf_core::config::Downloads as Config;
use jf_core::media::MediaInfo;
use jf_transcode::DeviceProfile;
use jf_transcode::command::EncodeSpec;
use jf_transcode::copies::{self, Device, Picks, Settings, Target};
use jf_transcode::types::VideoCodec;

use crate::auth::ClientInfo;

/// A failed copy is not tried again for this long; the original is served.
const FAILED_FOR: Duration = Duration::from_secs(6 * 3600);
/// Copies made or served this recently are never trimmed.
const KEEP_RECENT: Duration = Duration::from_secs(3600);
/// Encode speed assumed before one has been measured, x real time.
const ASSUMED_SPEED: f64 = 8.0;
/// A download being sent as it's made gets a byte at least this often,
/// so the phone doesn't time out (iOS gives up after 60 s of nothing).
const KEEPALIVE: Duration = Duration::from_secs(15);
/// Room in the waiting `free` box: a byte per [`KEEPALIVE`] lasts a day
/// and a half.
const PAD: u64 = 8192;

/// What an iPhone download gets.
#[derive(Debug, Clone, PartialEq)]
pub enum Live {
    /// The finished copy.
    Ready(PathBuf),
    /// Being made; send it as it grows.
    Making(PathBuf),
}

enum Making {
    Busy,
    Done,
    Failed,
}

/// What a download request gets.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// The copy, ready to serve.
    Ready(PathBuf),
    /// Being made; ask again in about this many seconds.
    Pending { retry_after: u64 },
    /// Serve the original file.
    Original,
}

#[derive(Debug)]
enum Status {
    Queued,
    Running { done: f64, started: Instant },
    Failed(Instant),
}

#[derive(Debug)]
struct Job {
    spec: EncodeSpec,
    target: Target,
    subtitles: Vec<i32>,
    duration: f64,
    status: Status,
}

#[derive(Default)]
struct State {
    /// By output path.
    jobs: HashMap<PathBuf, Job>,
    queue: VecDeque<PathBuf>,
    /// What each device (by device id) plays, from its playback profiles.
    devices: HashMap<String, Device>,
}

struct Inner {
    cfg: Config,
    dir: PathBuf,
    transcoder: jf_transcode::Transcoder,
    state: Mutex<State>,
    wake: tokio::sync::Notify,
}

/// The phone-copy service. Cheap to clone.
#[derive(Clone)]
pub struct Downloads {
    inner: Arc<Inner>,
}

impl Downloads {
    /// Copies are kept in `dir`; call [`Downloads::start`] to run the
    /// encoder.
    #[must_use]
    pub fn new(cfg: Config, dir: PathBuf, transcoder: jf_transcode::Transcoder) -> Self {
        Self {
            inner: Arc::new(Inner {
                cfg,
                dir,
                transcoder,
                state: Mutex::new(State::default()),
                wake: tokio::sync::Notify::new(),
            }),
        }
    }

    #[must_use]
    pub fn enabled(&self) -> bool {
        self.inner.cfg.phone_copies
    }

    /// Run the encoder and the cache trimming, forever.
    pub fn start(&self) {
        if !self.enabled() {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move { me.work().await });
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                me.trim().await;
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
        });
    }

    /// Note what a device plays, from the profile it sent with
    /// `PlaybackInfo`. Downloads carry no profile.
    pub fn remember(&self, client: &ClientInfo, profile: &DeviceProfile) {
        let Some(id) = client.device_id.clone() else {
            return;
        };
        let Some(dev) = device_from(profile, is_apple(client)) else {
            // A music player's profile, or none worth keeping.
            return;
        };
        self.inner.state.lock().unwrap().devices.insert(id, dev);
    }

    /// Is this request a phone app downloading? Then what does the phone
    /// play. `via_download_manager`: Android's system downloader is
    /// fetching (`User-Agent: AndroidDownloadManager/...`).
    #[must_use]
    pub fn phone(&self, client: &ClientInfo, via_download_manager: bool) -> Option<Device> {
        if !self.enabled() {
            return None;
        }
        let name = client.client.as_deref().unwrap_or("").to_ascii_lowercase();
        let android_app =
            (name.contains("android") && !name.contains("tv")) || name.contains("findroid");
        if !(android_app || via_download_manager) {
            return None;
        }
        let known = client
            .device_id
            .as_ref()
            .and_then(|id| self.inner.state.lock().unwrap().devices.get(id).copied());
        // Unknown phones: Android 10 and later decode AV1 (in software
        // where the chip can't), and every phone decodes HEVC. A phone that
        // told us otherwise gets what it said.
        Some(known.unwrap_or(Device {
            av1: true,
            hevc: true,
            apple: false,
        }))
    }

    fn settings(&self) -> Settings {
        Settings {
            max_height: self.inner.cfg.max_height,
            av1_bitrate: self.inner.cfg.av1_kbps.max(100) * 1000,
        }
    }

    /// The copy for `input` on `dev`: ready, queued (and how long it may
    /// take), or not wanted. `urgent` puts it at the front of the queue
    /// (someone is waiting for it now).
    pub async fn request(
        &self,
        input: &Path,
        info: &MediaInfo,
        dev: Device,
        urgent: bool,
    ) -> Answer {
        let Some(target) = copies::plan(
            info,
            input.extension().and_then(|e| e.to_str()),
            dev,
            self.inner.transcoder.hardware().encoders,
            self.settings(),
        ) else {
            return Answer::Original;
        };
        let duration = info.run_time_ticks.map_or(0.0, |t| t as f64 / 10_000_000.0);
        // A copy the cache can't hold would be trimmed before it's fetched.
        if target.estimated_size(duration) > self.budget() {
            return Answer::Original;
        }
        let Some(out) = self.path_for(input, &target, "").await else {
            return Answer::Original;
        };
        if tokio::fs::try_exists(&out).await.unwrap_or(false) {
            jf_transcode::cache::touch(&out);
            return Answer::Ready(out);
        }
        let mut st = self.inner.state.lock().unwrap();
        if let Some(Job {
            status: Status::Failed(at),
            ..
        }) = st.jobs.get(&out)
        {
            if at.elapsed() < FAILED_FOR {
                return Answer::Original;
            }
            st.jobs.remove(&out);
        }
        if !st.jobs.contains_key(&out) {
            tracing::info!(input = %input.display(), copy = %target.name(), "queued download copy");
            st.jobs.insert(
                out.clone(),
                Job {
                    spec: copies::encode_spec(input.to_owned(), info, &target),
                    subtitles: copies::subtitle_indexes(info),
                    target,
                    duration,
                    status: Status::Queued,
                },
            );
            st.queue.push_back(out.clone());
        }
        if urgent && let Some(pos) = st.queue.iter().position(|p| p == &out) {
            let p = st.queue.remove(pos).expect("position is in range");
            st.queue.push_front(p);
        }
        let wait = estimate(&st, &out);
        drop(st);
        self.inner.wake.notify_one();
        Answer::Pending {
            retry_after: wait.clamp(30, 3600),
        }
    }

    /// The copy an iPhone would download of `input`, with the tracks it
    /// picked, and where it lives: `None` when the original is about as
    /// small (unless `force`: the phone can't play the original), too big
    /// for the cache, or the copy failed lately.
    pub async fn copy_for(
        &self,
        input: &Path,
        info: &MediaInfo,
        dev: Device,
        force: bool,
        picks: &Picks,
    ) -> Option<(Target, PathBuf)> {
        if !self.enabled() {
            return None;
        }
        let ext = input.extension().and_then(|e| e.to_str());
        let enc = self.inner.transcoder.hardware().encoders;
        let target = if force {
            copies::target(info, ext, dev, enc, self.settings())
        } else {
            copies::plan(info, ext, dev, enc, self.settings())
        }?;
        let duration = info.run_time_ticks.map_or(0.0, |t| t as f64 / 10_000_000.0);
        if target.estimated_size(duration) > self.budget() {
            return None;
        }
        let out = self.path_for(input, &target, &picks.key()).await?;
        let failed = matches!(
            self.inner.state.lock().unwrap().jobs.get(&out),
            Some(Job { status: Status::Failed(at), .. }) if at.elapsed() < FAILED_FOR
        );
        (!failed).then_some((target, out))
    }

    /// An iPhone downloading `input`: the copy if it's made, else start
    /// making it now (ahead of the queue) and say where it is being
    /// written, to be sent as it grows (see [`Downloads::stream`]). The
    /// iPhone app saves whatever it is sent, error or not, so it can't be
    /// asked to come back later. `None`: send the original.
    pub async fn live(
        &self,
        input: &Path,
        info: &MediaInfo,
        dev: Device,
        force: bool,
        picks: &Picks,
    ) -> Option<Live> {
        let (target, out) = self.copy_for(input, info, dev, force, picks).await?;
        if tokio::fs::try_exists(&out).await.unwrap_or(false) {
            jf_transcode::cache::touch(&out);
            return Some(Live::Ready(out));
        }
        let start = {
            let mut st = self.inner.state.lock().unwrap();
            if let Some(Job {
                status: Status::Failed(_),
                ..
            }) = st.jobs.get(&out)
            {
                st.jobs.remove(&out);
            }
            if !st.jobs.contains_key(&out) {
                tracing::info!(input = %input.display(), copy = %target.name(), "iPhone download copy");
                let duration = info.run_time_ticks.map_or(0.0, |t| t as f64 / 10_000_000.0);
                st.jobs.insert(
                    out.clone(),
                    Job {
                        spec: copies::encode_spec_with(input.to_owned(), info, &target, picks),
                        subtitles: copies::subtitle_indexes(info),
                        target,
                        duration,
                        status: Status::Queued,
                    },
                );
            }
            // Queued behind other copies: take it out and start it now.
            st.queue.retain(|p| p != &out);
            begin(&mut st, &out)
        };
        if let Some(job) = start {
            let me = self.clone();
            let out = out.clone();
            tokio::spawn(async move { me.run(out, job).await });
        }
        Some(Live::Making(out))
    }

    /// Where the copy at `out` stands.
    fn progress_of(&self, out: &Path) -> Making {
        match self.inner.state.lock().unwrap().jobs.get(out) {
            Some(Job {
                status: Status::Failed(_),
                ..
            }) => Making::Failed,
            Some(_) => Making::Busy,
            None if out.exists() => Making::Done,
            None => Making::Failed,
        }
    }

    /// The copy at `out` as it is written, start to end. While the GPU is
    /// busy and nothing has been written yet, the body starts with an MP4
    /// `free` box, fed a byte at a time so the phone doesn't give up
    /// waiting; players skip it.
    #[must_use]
    pub fn stream(&self, out: PathBuf) -> tokio::sync::mpsc::Receiver<std::io::Result<Bytes>> {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let me = self.clone();
        tokio::spawn(async move { me.feed(out, tx).await });
        rx
    }

    async fn feed(&self, out: PathBuf, tx: tokio::sync::mpsc::Sender<std::io::Result<Bytes>>) {
        use tokio::io::AsyncReadExt;
        let part = copies::part_path(&out);
        let mut owed: Option<u64> = None;
        let mut quiet = Instant::now();
        // Wait for the encode to start writing.
        let (mut file, mut finished) = loop {
            match self.progress_of(&out) {
                Making::Done => match tokio::fs::File::open(&out).await {
                    Ok(f) => break (f, true),
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                },
                Making::Failed => {
                    let _ = tx.send(Err(failed())).await;
                    return;
                }
                Making::Busy => {
                    if std::fs::metadata(&part).is_ok_and(|m| m.len() > 0)
                        && let Ok(f) = tokio::fs::File::open(&part).await
                    {
                        break (f, false);
                    }
                }
            }
            if quiet.elapsed() >= KEEPALIVE {
                let chunk = match owed {
                    None => {
                        owed = Some(PAD);
                        let mut b = ((PAD + 8) as u32).to_be_bytes().to_vec();
                        b.extend_from_slice(b"free");
                        b
                    }
                    Some(0) => {
                        let _ = tx.send(Err(failed())).await;
                        return;
                    }
                    Some(n) => {
                        owed = Some(n - 1);
                        vec![0]
                    }
                };
                if tx.send(Ok(Bytes::from(chunk))).await.is_err() {
                    return;
                }
                quiet = Instant::now();
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        if let Some(n) = owed
            && n > 0
            && tx.send(Ok(Bytes::from(vec![0; n as usize]))).await.is_err()
        {
            return;
        }
        let mut sent = 0u64;
        let mut ino = inode(&file).await;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            match file.read(&mut buf).await {
                Ok(0) => {}
                Ok(n) => {
                    sent += n as u64;
                    if tx
                        .send(Ok(Bytes::copy_from_slice(&buf[..n])))
                        .await
                        .is_err()
                    {
                        // The phone went away; the copy is still made,
                        // for its next try.
                        return;
                    }
                    continue;
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            }
            if finished {
                return;
            }
            match self.progress_of(&out) {
                // Written and closed: whatever is left, then the end.
                Making::Done => {
                    // The finished file must be the one being sent: an
                    // encoder that failed and was replaced left this one
                    // cut short.
                    let done = std::fs::metadata(&out).ok().map(|m| {
                        use std::os::unix::fs::MetadataExt;
                        m.ino()
                    });
                    if done != ino {
                        if sent > 0 {
                            let _ = tx.send(Err(failed())).await;
                            return;
                        }
                        match tokio::fs::File::open(&out).await {
                            Ok(f) => {
                                file = f;
                                ino = inode(&file).await;
                            }
                            Err(e) => {
                                let _ = tx.send(Err(e)).await;
                                return;
                            }
                        }
                    }
                    finished = true;
                }
                // A cut-off film must not look like a finished download:
                // end the body with an error.
                Making::Failed => {
                    let _ = tx.send(Err(failed())).await;
                    return;
                }
                Making::Busy => {
                    // Started again on another encoder: a new file.
                    let now = std::fs::metadata(&part).ok().map(|m| {
                        use std::os::unix::fs::MetadataExt;
                        m.ino()
                    });
                    if now.is_some() && now != ino {
                        if sent > 0 {
                            let _ = tx.send(Err(failed())).await;
                            return;
                        }
                        match tokio::fs::File::open(&part).await {
                            Ok(f) => {
                                file = f;
                                ino = inode(&file).await;
                            }
                            Err(e) => {
                                let _ = tx.send(Err(e)).await;
                                return;
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
            }
        }
    }

    /// Where the copy `t` of `input` lives: named by the file (path, size,
    /// modification time), the copy's settings and the tracks picked
    /// (`picks`, empty for the defaults), so a replaced file gets a new
    /// copy.
    async fn path_for(&self, input: &Path, t: &Target, picks: &str) -> Option<PathBuf> {
        let meta = tokio::fs::metadata(input).await.ok()?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let (path, len, mtime, name) = (
            input.to_string_lossy(),
            meta.len().to_string(),
            mtime.to_string(),
            t.name(),
        );
        let mut parts: Vec<&str> = vec![&path, &len, &mtime, &name];
        // Default tracks keep the names copies had before picks existed.
        if !picks.is_empty() {
            parts.push(picks);
        }
        let key = jf_transcode::cache::key(&parts);
        Some(
            self.inner
                .dir
                .join(format!("{key}.{}", t.container.extension())),
        )
    }

    async fn work(&self) {
        loop {
            let next = {
                let mut st = self.inner.state.lock().unwrap();
                st.queue
                    .pop_front()
                    .and_then(|p| begin(&mut st, &p).map(|j| (p, j)))
            };
            match next {
                Some((out, job)) => self.run(out, job).await,
                None => self.inner.wake.notified().await,
            }
        }
    }

    /// Encode one copy (already marked running by [`begin`]).
    async fn run(&self, out: PathBuf, (spec, target, subs): (EncodeSpec, Target, Vec<i32>)) {
        let me = self.clone();
        let key = out.clone();
        let progress = move |secs: f64| {
            let mut st = me.inner.state.lock().unwrap();
            if let Some(Job {
                status: Status::Running { done, .. },
                ..
            }) = st.jobs.get_mut(&key)
            {
                *done = done.max(secs);
            }
        };
        let result = self
            .inner
            .transcoder
            .encode_file(&spec, target.container, &subs, &out, &progress)
            .await;
        {
            let mut st = self.inner.state.lock().unwrap();
            match result {
                Ok(()) => {
                    st.jobs.remove(&out);
                }
                Err(e) => {
                    tracing::error!(input = %spec.input.display(), error = %e, "download copy failed; the original will be served");
                    if let Some(j) = st.jobs.get_mut(&out) {
                        j.status = Status::Failed(Instant::now());
                    }
                }
            }
        }
        self.trim().await;
    }

    fn budget(&self) -> u64 {
        self.inner.cfg.cache_max_gb.saturating_mul(1_000_000_000)
    }

    /// Delete the least recently downloaded copies over the budget.
    async fn trim(&self) {
        let dir = self.inner.dir.clone();
        let budget = self.budget();
        let busy: HashSet<PathBuf> = self
            .inner
            .state
            .lock()
            .unwrap()
            .jobs
            .keys()
            .cloned()
            .collect();
        let freed = tokio::task::spawn_blocking(move || trim_dir(&dir, budget, &busy))
            .await
            .unwrap_or(0);
        if freed > 0 {
            tracing::info!(freed_mb = freed / 1_000_000, "trimmed download copies");
        }
    }
}

/// Mark the queued job at `out` running and hand out what it needs.
/// `None` if there is no such job or it is already running.
fn begin(st: &mut State, out: &Path) -> Option<(EncodeSpec, Target, Vec<i32>)> {
    let j = st.jobs.get_mut(out)?;
    if !matches!(j.status, Status::Queued) {
        return None;
    }
    j.status = Status::Running {
        done: 0.0,
        started: Instant::now(),
    };
    Some((j.spec.clone(), j.target, j.subtitles.clone()))
}

fn failed() -> std::io::Error {
    std::io::Error::other("the download copy could not be made")
}

async fn inode(f: &tokio::fs::File) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    f.metadata().await.ok().map(|m| m.ino())
}

/// Seconds until the copy at `out` should be ready.
fn estimate(st: &State, out: &Path) -> u64 {
    let speed = st
        .jobs
        .values()
        .find_map(|j| match j.status {
            Status::Running { done, started } if done > 30.0 => {
                Some(done / started.elapsed().as_secs_f64().max(1.0))
            }
            _ => None,
        })
        .unwrap_or(ASSUMED_SPEED)
        .max(0.5);
    let remaining = |j: &Job| match j.status {
        Status::Running { done, .. } => (j.duration - done).max(0.0),
        _ => j.duration,
    };
    let mut secs: f64 = st
        .jobs
        .values()
        .filter(|j| matches!(j.status, Status::Running { .. }))
        .map(remaining)
        .sum();
    if st
        .jobs
        .get(out)
        .is_some_and(|j| matches!(j.status, Status::Queued))
    {
        for p in &st.queue {
            if let Some(j) = st.jobs.get(p) {
                secs += remaining(j);
            }
            if p == out {
                break;
            }
        }
    }
    // A little slack for the muxer to finish and the client to come back.
    (secs / speed) as u64 + 15
}

fn mtime_age(p: &Path) -> Option<Duration> {
    std::fs::metadata(p).ok()?.modified().ok()?.elapsed().ok()
}

fn trim_dir(dir: &Path, budget: u64, busy: &HashSet<PathBuf>) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| {
                (
                    m.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    m.len(),
                    e.path(),
                )
            })
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= budget {
        return 0;
    }
    files.sort();
    let mut freed = 0;
    for (_, len, path) in files {
        if total <= budget {
            break;
        }
        let part_of_busy = busy
            .iter()
            .any(|b| path.to_string_lossy().starts_with(&*b.to_string_lossy()));
        // Just made or just served: a phone may be fetching it.
        let recent = mtime_age(&path).is_some_and(|a| a < KEEP_RECENT);
        if part_of_busy || recent {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            total -= len;
            freed += len;
        }
    }
    freed
}

/// Jellyfin for Android's download queue fetches the items it is about to
/// download in one request, `/Items?Ids=..&Fields=MediaSources,Path`.
/// Queue their copies now, so later episodes are being encoded while the
/// app waits for the first.
pub fn prequeue(
    s: &crate::state::AppState,
    auth: &crate::auth::Authed,
    v: &crate::routes::items::Viewer,
    q: &crate::query::Q,
) {
    let ids = q.ids("Ids");
    if ids.is_empty() {
        return;
    }
    let mut fields: Vec<String> = q
        .list("Fields")
        .iter()
        .flat_map(|f| f.split(','))
        .map(|f| f.trim().to_ascii_lowercase())
        .filter(|f| !f.is_empty())
        .collect();
    fields.sort();
    if fields != ["mediasources", "path"] {
        return;
    }
    let Some(dev) = s.downloads.phone(&client_of(auth), false) else {
        return;
    };
    let s = s.clone();
    let v = crate::routes::items::Viewer {
        user: v.user,
        libraries: v.libraries.clone(),
        is_admin: v.is_admin,
    };
    tokio::spawn(async move {
        for id in ids {
            let Ok(item) = crate::routes::items::visible_item(&s, &v, id).await else {
                continue;
            };
            if item.kind.media_type() != Some("Video")
                || item.video_type.as_deref().is_some_and(|t| t != "VideoFile")
            {
                continue;
            }
            let (Some(path), Some(info)) =
                (item.path.as_deref(), crate::item_dto::media_info(&item))
            else {
                continue;
            };
            s.downloads
                .request(Path::new(path), &info, dev, false)
                .await;
        }
    });
}

/// Who is asking: the request's own client headers, filled in from the
/// session's login when the request carried only a token (`ApiKey=` in a
/// download URL).
#[must_use]
pub fn client_of(auth: &crate::auth::Authed) -> ClientInfo {
    let mut c = auth.client.clone();
    if let Some((_, session)) = &auth.user {
        let fill = |v: &mut Option<String>, s: &str| {
            if v.as_deref().is_none_or(str::is_empty) && !s.is_empty() {
                *v = Some(s.to_owned());
            }
        };
        fill(&mut c.client, &session.client);
        fill(&mut c.device, &session.device_name);
        fill(&mut c.device_id, &session.device_id);
    }
    c
}

fn is_apple(client: &ClientInfo) -> bool {
    let s = format!(
        "{} {}",
        client.client.as_deref().unwrap_or(""),
        client.device.as_deref().unwrap_or("")
    )
    .to_ascii_lowercase();
    ["ios", "iphone", "ipad", "swiftfin"]
        .iter()
        .any(|k| s.contains(k))
}

/// What a device plays, from its profile. `None` for a profile without
/// video (a music player's).
#[must_use]
pub fn device_from(profile: &DeviceProfile, apple: bool) -> Option<Device> {
    let codecs = profile_video_codecs(profile);
    if codecs.is_empty() {
        return None;
    }
    Some(Device {
        av1: codecs.contains(&VideoCodec::Av1),
        hevc: codecs.contains(&VideoCodec::Hevc),
        apple,
    })
}

/// The iPhone app (Jellyfin for iOS) asking `PlaybackInfo` for a download:
/// its download profile is its playback one with the HLS transcodes taken
/// out, leaving whole-file (`http`) ones. Players always offer HLS.
#[must_use]
pub fn is_iphone_download(client: &ClientInfo, profile: &DeviceProfile) -> bool {
    let video = |protocol: &str| {
        profile.transcoding_profiles.iter().any(|t| {
            t.kind.eq_ignore_ascii_case("Video") && t.protocol.eq_ignore_ascii_case(protocol)
        })
    };
    let apple = is_apple(client) || profile.name.to_ascii_lowercase().contains("ios");
    apple && video("http") && !video("hls")
}

/// The video codecs a profile plays, directly or as a transcode.
fn profile_video_codecs(p: &DeviceProfile) -> Vec<VideoCodec> {
    let lists = p
        .direct_play_profiles
        .iter()
        .filter(|d| d.kind.eq_ignore_ascii_case("Video"))
        .map(|d| d.video_codec.as_str())
        .chain(
            p.transcoding_profiles
                .iter()
                .filter(|t| t.kind.eq_ignore_ascii_case("Video"))
                .map(|t| t.video_codec.as_str()),
        );
    let mut out = Vec::new();
    for list in lists {
        for c in list.split(',') {
            if let Some(v) = VideoCodec::parse(c)
                && !out.contains(&v)
            {
                out.push(v);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(name: &str, device: &str) -> ClientInfo {
        ClientInfo {
            client: Some(name.into()),
            device: Some("Pixel".into()),
            device_id: Some(device.into()),
            version: None,
            token: None,
        }
    }

    fn service(on: bool) -> Downloads {
        let cfg = Config {
            phone_copies: on,
            ..Config::default()
        };
        let hw = jf_transcode::Hardware::cpu_only(jf_transcode::command::CpuTonemap::None);
        let t = jf_transcode::Transcoder::new(
            "ffmpeg".into(),
            "/tmp/none".into(),
            hw,
            jf_core::config::Transcoding::default(),
        );
        Downloads::new(cfg, "/tmp/none-copies".into(), t)
    }

    #[test]
    fn only_phone_apps_get_copies() {
        let d = service(true);
        assert!(d.phone(&client("Jellyfin Android", "a"), false).is_some());
        assert!(d.phone(&client("Findroid", "a"), false).is_some());
        assert!(d.phone(&client("Jellyfin Web", "a"), true).is_some());
        assert!(d.phone(&client("Jellyfin Web", "a"), false).is_none());
        assert!(
            d.phone(&client("Jellyfin Android TV", "a"), false)
                .is_none()
        );
        assert!(
            service(false)
                .phone(&client("Jellyfin Android", "a"), true)
                .is_none()
        );
    }

    #[test]
    fn a_phone_without_av1_gets_hevc() {
        let d = service(true);
        let p: DeviceProfile = serde_json::from_value(serde_json::json!({
            "DirectPlayProfiles": [{"Type": "Video", "Container": "mp4,mkv", "VideoCodec": "h264,hevc"}],
            "TranscodingProfiles": [{"Type": "Video", "Container": "ts", "VideoCodec": "h264", "Protocol": "hls"}]
        }))
        .unwrap();
        let c = client("Jellyfin Android", "old-phone");
        d.remember(&c, &p);
        let dev = d.phone(&c, false).unwrap();
        assert!(!dev.av1 && dev.hevc);
        // Another phone, never seen: AV1.
        assert!(
            d.phone(&client("Jellyfin Android", "new"), false)
                .unwrap()
                .av1
        );
    }

    #[test]
    fn trimming_spares_fresh_copies() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("old.mkv");
        let new = dir.path().join("new.mkv");
        std::fs::write(&old, vec![0u8; 1000]).unwrap();
        std::fs::write(&new, vec![0u8; 1000]).unwrap();
        let f = std::fs::File::options().append(true).open(&old).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(7200))
            .unwrap();
        // Over budget even with nothing: only the old one goes.
        assert_eq!(trim_dir(dir.path(), 0, &HashSet::new()), 1000);
        assert!(!old.exists() && new.exists());
    }

    #[test]
    fn estimates_count_the_queue_ahead() {
        let mut st = State::default();
        let job = |status| Job {
            spec: jf_transcode::command::EncodeSpec {
                input: "/a".into(),
                video_in: jf_transcode::command::VideoIn::default(),
                audio_index: None,
                layout: jf_transcode::segments::Layout::new(10.0, None, 4.0),
                container: jf_transcode::types::SegmentContainer::Mp4,
                video_out: jf_transcode::command::VideoOut::Copy,
                audio_out: None,
                burn_in: None,
                audio_sample_rate: None,
            },
            target: copies::Target {
                codec: VideoCodec::Av1,
                level: jf_transcode::ladder::Level {
                    width: 1280,
                    height: 720,
                    video_bitrate: 1_000_000,
                },
                audio: jf_transcode::types::AudioCodec::Opus,
                audio_bitrate: 96_000,
                container: jf_transcode::command::FileContainer::Mkv,
                tonemap: false,
            },
            subtitles: vec![],
            duration: 800.0,
            status,
        };
        st.jobs.insert("/1".into(), job(Status::Queued));
        st.jobs.insert("/2".into(), job(Status::Queued));
        st.queue.extend([PathBuf::from("/1"), PathBuf::from("/2")]);
        // 800 s at 8x = 100 s each, plus slack.
        assert_eq!(estimate(&st, Path::new("/1")), 115);
        assert_eq!(estimate(&st, Path::new("/2")), 215);
    }
}
