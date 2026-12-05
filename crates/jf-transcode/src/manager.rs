//! Running encodes and handing out segments.
//!
//! A player asks for segment `n` of a level. If it is in the cache it is
//! served at once. If an encode is about to produce it, the request waits
//! for it. Otherwise (a seek, a level switch, a first play) a new encode
//! starts *at segment `n`*: thanks to the fixed segment grid it lines up
//! with everything already cached, so nothing restarts from zero and
//! nothing already encoded is thrown away.
//!
//! Encodes stop when they get too far ahead of the player, when nobody
//! has asked for them in a while, when they run into segments that are
//! already cached, or when the same player seeks elsewhere. GPU encodes
//! are capped; when the GPU is full new streams start on the CPU.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use jf_core::config::Transcoding;
use tokio::process::Command;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

use crate::cache;
use crate::command::{self, EncodeSpec, Tier, VideoOut, gpu_decodes};
use crate::hw::Hardware;
use crate::remux::Joiner;
use crate::types::HdrHandling;

/// How many segments ahead of the furthest request an encode may run
/// before it is paused...
const MAX_AHEAD: u32 = 30;
/// ...and how far the player gets into that lead before it resumes.
/// Pausing (rather than stopping and starting again further on) keeps one
/// encode for the whole episode: a restart costs a GPU start and leaves a
/// small audio gap where the new encode begins.
const RESUME_AHEAD: u32 = 20;
/// A request waits for a running encode if the segment is at most this
/// many segments past what it has produced; further away, a new encode
/// starts at the requested segment.
const JOIN_WINDOW: u32 = 4;
/// Encodes nobody has asked anything of for this long are stopped.
const IDLE: Duration = Duration::from_secs(45);
/// A GPU encode nobody has asked anything of for this long (players ask
/// every few seconds) gives its slot to a new viewer.
const STALE: Duration = Duration::from_secs(12);
/// Music transcodes at once.
const AUDIO_JOBS: usize = 4;
/// Longest a request waits for its segment.
const WAIT: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub enum TranscodeError {
    #[error("segment {0} is past the end")]
    OutOfRange(u32),
    #[error("could not start ffmpeg: {0}")]
    Spawn(std::io::Error),
    #[error("ffmpeg failed: {0}")]
    Failed(String),
    #[error("timed out waiting for segment {0}")]
    Timeout(u32),
    #[error("cache: {0}")]
    Io(#[from] std::io::Error),
}

/// One encode's settings plus where its output goes. Two requests with
/// the same key share segments.
#[derive(Debug, Clone)]
pub struct Stream {
    pub spec: Arc<EncodeSpec>,
    /// Cache key: the file (path, size, modification time) and every
    /// setting that changes the output.
    pub key: String,
}

impl Stream {
    /// Build the key from the spec and the file's metadata.
    pub fn new(spec: EncodeSpec) -> Self {
        let (size, mtime) = std::fs::metadata(&spec.input)
            .map(|m| {
                let t = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                (m.len(), t)
            })
            .unwrap_or_default();
        let key = cache::key(&[
            "v1",
            &spec.input.to_string_lossy(),
            &size.to_string(),
            &mtime.to_string(),
        ]) + "/"
            + &cache::key(&[&(format!(
                "{:?}|{:?}|{:?}|{:?}|{:?}|{}|{:?}",
                spec.video_out,
                spec.audio_out,
                spec.audio_index,
                spec.burn_in,
                spec.container,
                spec.layout.segment,
                spec.video_in.index,
            ) + &spec
                .audio_sample_rate
                .map(|r| format!("|{r}"))
                .unwrap_or_default())]);
        Self {
            spec: Arc::new(spec),
            key,
        }
    }
}

/// A file as it is now: path, size and modification time.
type FileKey = (PathBuf, u64, u64);

/// Who is asking: a play session (one player watching one thing).
pub type Owner = str;

struct Job {
    id: u64,
    owner: String,
    dir: PathBuf,
    tier: Tier,
    /// The video stream is copied, not encoded.
    video_copy: bool,
    /// The audio stream is copied (or absent), not encoded.
    audio_copy: bool,
    start: u32,
    started: SystemTime,
    /// The next segment not yet on disk.
    next: AtomicU32,
    /// The furthest segment asked of this encode.
    wanted: AtomicU32,
    last_demand: Mutex<Instant>,
    /// ffmpeg is paused (SIGSTOP), far enough ahead of the player. It
    /// still holds its slot, so a new encode may take it back.
    paused: AtomicBool,
    stop: AtomicBool,
    stopped: Notify,
    progress: Notify,
    /// `Some` once ffmpeg has exited: `Ok` for a clean end or a stop.
    exit: Mutex<Option<Result<(), String>>>,
}

impl Job {
    fn demand(&self, n: u32) {
        self.wanted.fetch_max(n, Ordering::Relaxed);
        *self.last_demand.lock().unwrap() = Instant::now();
    }

    fn finished(&self) -> bool {
        self.exit.lock().unwrap().is_some()
    }

    fn kill(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.stopped.notify_one();
    }
}

/// A running encode, for the dashboard.
#[derive(Debug, Clone)]
pub struct JobInfo {
    pub owner: String,
    pub tier: &'static str,
    pub start_segment: u32,
    pub next_segment: u32,
    pub input: PathBuf,
    pub video_direct: bool,
    pub audio_direct: bool,
}

#[derive(Default)]
struct State {
    jobs: Vec<Arc<Job>>,
    /// Per (stream key, owner): the encoder family in use, so a session
    /// never mixes segments from different encoders.
    families: HashMap<(String, String), &'static str>,
    /// Files whose GPU decode failed: decode those on the CPU.
    no_gpu_decode: HashSet<PathBuf>,
    /// Files no GPU tier could handle at all.
    no_gpu: HashSet<PathBuf>,
    /// Each device's current play session: a new one replaces the last
    /// (the player moved on to another item or stream).
    devices: HashMap<String, String>,
    /// Play sessions a newer one on the same device replaced, and when:
    /// their pending requests give up instead of starting encodes.
    superseded: HashMap<String, Instant>,
}

struct Inner {
    ffmpeg: PathBuf,
    root: PathBuf,
    hw: Hardware,
    cfg: Transcoding,
    gpu: Arc<Semaphore>,
    cpu: Arc<Semaphore>,
    /// Music transcodes, separate from video so a few listeners skipping
    /// tracks can't hold up a film falling back to the CPU.
    audio: Arc<Semaphore>,
    state: Mutex<State>,
    ids: AtomicU64,
    /// Serialises starting encodes per output directory.
    starting: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
    /// Keyframe indexes by file (path, size, modification time).
    keyframes: Mutex<HashMap<FileKey, Option<Arc<[f64]>>>>,
}

/// The transcoding service. Cheap to clone.
#[derive(Clone)]
pub struct Transcoder {
    inner: Arc<Inner>,
}

impl Transcoder {
    /// `cache_root` is the directory segments are kept in (on kenmore,
    /// `/cache/transcode` on NVMe).
    #[must_use]
    pub fn new(ffmpeg: PathBuf, cache_root: PathBuf, hw: Hardware, cfg: Transcoding) -> Self {
        let gpu = if hw.accel.is_some() {
            cfg.max_gpu_jobs.max(1)
        } else {
            0
        };
        Self {
            inner: Arc::new(Inner {
                ffmpeg,
                root: cache_root,
                gpu: Arc::new(Semaphore::new(gpu)),
                cpu: Arc::new(Semaphore::new(cfg.max_cpu_jobs.max(1))),
                audio: Arc::new(Semaphore::new(AUDIO_JOBS)),
                hw,
                cfg,
                state: Mutex::new(State::default()),
                ids: AtomicU64::new(1),
                keyframes: Mutex::new(HashMap::new()),
                starting: Mutex::new(HashMap::new()),
            }),
        }
    }

    #[must_use]
    pub fn hardware(&self) -> &Hardware {
        &self.inner.hw
    }

    pub(crate) fn ffmpeg(&self) -> &Path {
        &self.inner.ffmpeg
    }

    /// The best tier for a whole-file encode of `spec`, ignoring load.
    pub(crate) fn tier_for(&self, spec: &EncodeSpec) -> Tier {
        let st = self.inner.state.lock().unwrap();
        self.preferred_tier(spec, &st)
    }

    /// Free GPU slots right now.
    pub(crate) fn gpu_free(&self) -> usize {
        self.inner.gpu.available_permits()
    }

    /// A GPU or CPU slot for `tier`, shared with streaming encodes.
    pub(crate) async fn slot(&self, tier: Tier) -> Option<OwnedSemaphorePermit> {
        self.acquire(tier).await
    }

    /// Music for `/Audio/{id}/universal`: transcoded from `start` seconds,
    /// or from the cache.
    ///
    /// # Errors
    /// If ffmpeg can't be started.
    pub async fn audio(
        &self,
        input: &Path,
        out: &crate::audio::AudioOut,
        start: f64,
    ) -> std::io::Result<crate::audio::AudioStream> {
        crate::audio::stream(
            &self.inner.ffmpeg,
            &self.inner.root,
            input,
            out,
            start,
            &self.inner.audio,
        )
        .await
    }

    /// The video keyframes of a file, when its container has an index we
    /// can read (Matroska): what a remux needs. Remembered per file.
    pub async fn keyframes(
        &self,
        path: &Path,
        container: Option<&str>,
        video_index: i32,
    ) -> Option<Arc<[f64]>> {
        if !crate::keyframes::is_matroska(container) {
            return None;
        }
        let meta = tokio::fs::metadata(path).await.ok()?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let key = (path.to_owned(), meta.len(), mtime);
        if let Some(k) = self.inner.keyframes.lock().unwrap().get(&key) {
            return k.clone();
        }
        let p = path.to_owned();
        let found = tokio::task::spawn_blocking(move || {
            crate::keyframes::matroska(&p, video_index)
        })
        .await
        .ok()
        .and_then(|r| {
            r.map_err(|e| tracing::debug!(path = %path.display(), error = %e, "no keyframe index"))
                .ok()
        })
        .flatten()
        .map(Arc::<[f64]>::from);
        let mut cache = self.inner.keyframes.lock().unwrap();
        if cache.len() > 256 {
            cache.clear();
        }
        cache.insert(key, found.clone());
        found
    }

    /// The best tier for this stream, ignoring load.
    fn preferred_tier(&self, spec: &EncodeSpec, st: &State) -> Tier {
        let Some(accel) = self.inner.hw.accel else {
            return Tier::Cpu;
        };
        let VideoOut::Encode { codec, hdr, .. } = &spec.video_out else {
            return Tier::Cpu;
        };
        let enc = self.inner.hw.encoders;
        let can_encode = match codec {
            crate::types::VideoCodec::H264 => true,
            crate::types::VideoCodec::Hevc => enc.hevc,
            crate::types::VideoCodec::Av1 => enc.av1,
        } && (*hdr != HdrHandling::Keep || enc.ten_bit_for(*codec));
        if !can_encode || st.no_gpu.contains(&spec.input) {
            return Tier::Cpu;
        }
        let gpu_tonemap_missing =
            *hdr == HdrHandling::Tonemap && self.inner.hw.toolbox.gpu_tonemap.is_none();
        let text_burn = spec.burn_in.as_ref().is_some_and(command::BurnIn::is_text);
        // Only OpenCL tone mapping moves frames to QSV by itself; every
        // other full-GPU chain needs a mapping that works here.
        let tb = &self.inner.hw.toolbox;
        let opencl_moves =
            *hdr == HdrHandling::Tonemap && tb.gpu_tonemap == Some(command::GpuTonemap::Opencl);
        let no_qsv_path = accel == command::Accel::Qsv && tb.qsv_map.is_none() && !opencl_moves;
        let decodable = gpu_decodes(&spec.video_in)
            && !gpu_tonemap_missing
            && !text_burn
            && !st.no_gpu_decode.contains(&spec.input);
        // Without a QSV hand-off, SDR can still stay on the GPU end to end
        // through VA-API.
        if decodable
            && no_qsv_path
            && *hdr == HdrHandling::Sdr
            && spec.burn_in.is_none()
            && tb.vaapi_sdr.has(*codec)
        {
            return Tier::Gpu(command::Accel::Vaapi);
        }
        if !gpu_decodes(&spec.video_in)
            || no_qsv_path
            || gpu_tonemap_missing
            || text_burn
            || st.no_gpu_decode.contains(&spec.input)
        {
            Tier::CpuDecode(accel)
        } else {
            Tier::Gpu(accel)
        }
    }

    fn dir(&self, stream: &Stream, family: &str) -> PathBuf {
        self.inner.root.join(&stream.key).join(family)
    }

    fn segment_path(&self, stream: &Stream, family: &str, n: u32) -> PathBuf {
        self.dir(stream, family)
            .join(format!("{n}.{}", stream.spec.container.extension()))
    }

    /// Pick (and remember) the encoder family for this session: one that
    /// already has segment `n` cached, else the preferred one if the GPU
    /// has room, else the CPU.
    fn family_for(&self, stream: &Stream, owner: &Owner, n: u32) -> (&'static str, Tier) {
        let mut st = self.inner.state.lock().unwrap();
        let preferred = self.preferred_tier(&stream.spec, &st);
        let k = (stream.key.clone(), owner.to_owned());
        if let Some(f) = st.families.get(&k).copied() {
            let tier = if f == preferred.encoder_family() {
                preferred
            } else {
                Tier::Cpu
            };
            return (f, tier);
        }
        let is_copy = matches!(stream.spec.video_out, VideoOut::Copy);
        let (family, tier) = if is_copy {
            ("copy", Tier::Cpu)
        } else if self
            .segment_path(stream, preferred.encoder_family(), n)
            .exists()
        {
            (preferred.encoder_family(), preferred)
        } else if self.segment_path(stream, "cpu", n).exists() {
            ("cpu", Tier::Cpu)
        } else if preferred.uses_gpu()
            && self.inner.gpu.available_permits() == 0
            && !Self::reclaim_gpu(&st)
            && cpu_keeps_up(&stream.spec)
        {
            // The GPU is full of encodes people are watching: start this
            // one on the CPU, where H.264 keeps up. HEVC and AV1 would not,
            // so those wait for a GPU slot instead.
            tracing::info!(input = %stream.spec.input.display(), "GPU busy, transcoding on the CPU");
            ("cpu", Tier::Cpu)
        } else {
            (preferred.encoder_family(), preferred)
        };
        st.families.insert(k, family);
        (family, tier)
    }

    /// Stop the GPU encode that has gone longest without a request, if
    /// nobody has asked anything of it for [`STALE`]: its player paused,
    /// or left without saying so. True if one was stopped.
    fn reclaim_gpu(st: &State) -> bool {
        let stale = st
            .jobs
            .iter()
            .filter(|j| j.tier.uses_gpu() && !j.finished() && !j.stop.load(Ordering::Relaxed))
            .map(|j| (j.last_demand.lock().unwrap().elapsed(), j))
            .filter(|(idle, j)| *idle > STALE || j.paused.load(Ordering::Relaxed))
            .max_by_key(|(idle, _)| *idle);
        if let Some((idle, j)) = stale {
            tracing::info!(
                job = j.id,
                idle_secs = idle.as_secs(),
                "GPU full: stopping an encode nobody is fetching"
            );
            j.kill();
            true
        } else {
            false
        }
    }

    /// Note which device `owner` (a play session) plays on. When a device
    /// starts a new play session (the next episode, another file), the
    /// encodes of its previous one stop: players don't always say they
    /// left, and skipping through a season would otherwise leave an
    /// encode running for every episode.
    pub fn claim(&self, device: &str, owner: &Owner) {
        let mut st = self.inner.state.lock().unwrap();
        // A late request from a replaced session doesn't take the device
        // back.
        if st.superseded.contains_key(owner) {
            return;
        }
        st.superseded
            .retain(|_, at| at.elapsed() < Duration::from_secs(3600));
        let previous = st.devices.insert(device.to_owned(), owner.to_owned());
        if let Some(prev) = previous.filter(|p| p != owner) {
            let mut stopped = 0;
            for j in st.jobs.iter().filter(|j| j.owner == prev) {
                j.kill();
                stopped += 1;
            }
            if stopped > 0 {
                tracing::info!(
                    device,
                    stopped,
                    "player moved on: stopping its previous encodes"
                );
            }
            st.families.retain(|(_, o), _| *o != prev);
            st.superseded.insert(prev, Instant::now());
        }
    }

    /// The init segment of an fMP4 stream. `hint` is the segment the
    /// player will ask for first.
    ///
    /// # Errors
    /// If no encode can produce it.
    pub async fn init_segment(
        &self,
        stream: &Stream,
        owner: &Owner,
        hint: u32,
    ) -> Result<PathBuf, TranscodeError> {
        let (family, _) = self.family_for(stream, owner, hint);
        let dir = self.dir(stream, family);
        let init = dir.join("init.mp4");
        if init.exists() {
            cache::touch(&init);
            return Ok(init);
        }
        // Any finished encode's header will do: they are identical.
        if self.adopt_init(&dir, &init)? {
            return Ok(init);
        }
        self.segment(stream, owner, hint).await?;
        // The encode may have fallen back to another encoder family.
        let (family, _) = self.family_for(stream, owner, hint);
        let dir = self.dir(stream, family);
        let init = dir.join("init.mp4");
        if init.exists() || self.adopt_init(&dir, &init)? {
            cache::touch(&init);
            return Ok(init);
        }
        Err(TranscodeError::Failed("no init segment written".into()))
    }

    fn adopt_init(&self, dir: &Path, init: &Path) -> Result<bool, TranscodeError> {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return Ok(false);
        };
        let ext = "mp4";
        let has_segment = std::fs::read_dir(dir)?.flatten().any(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(&format!(".{ext}")))
                .is_some_and(|s| s.parse::<u32>().is_ok())
        });
        if !has_segment {
            return Ok(false);
        }
        for e in rd.flatten() {
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with("init-")
                && name.ends_with(".mp4")
                && e.metadata().is_ok_and(|m| m.len() > 0)
            {
                let tmp = dir.join(format!("init.mp4.{}", std::process::id()));
                std::fs::copy(e.path(), &tmp)?;
                std::fs::rename(&tmp, init)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Segment `n` of `stream`, encoding it if needed.
    ///
    /// # Errors
    /// If `n` is past the end, ffmpeg fails on every tier, or it takes
    /// too long.
    pub async fn segment(
        &self,
        stream: &Stream,
        owner: &Owner,
        n: u32,
    ) -> Result<PathBuf, TranscodeError> {
        if n >= stream.spec.layout.count() {
            return Err(TranscodeError::OutOfRange(n));
        }
        if matches!(stream.spec.video_out, VideoOut::Copy) && stream.spec.layout.cuts.is_none() {
            // Copied video can only be cut at the source's own keyframes.
            return Err(TranscodeError::Failed(
                "video copy needs a keyframe-based segment layout".into(),
            ));
        }
        let deadline = Instant::now() + WAIT;
        let mut attempts = 0;
        loop {
            self.check_current(owner)?;
            let (family, tier) = self.family_for(stream, owner, n);
            let path = self.segment_path(stream, family, n);
            let dir = self.dir(stream, family);
            if path.exists() {
                cache::touch(&path);
                self.note_demand(&dir, owner, n);
                return Ok(path);
            }
            let job = match self.joinable(&dir, n) {
                Some(j) => j,
                None => {
                    attempts += 1;
                    if attempts > 4 {
                        return Err(TranscodeError::Failed(
                            "gave up after repeated failures".into(),
                        ));
                    }
                    self.start(stream, owner, family, tier, n).await?
                }
            };
            job.demand(n);
            match self.wait_for(&job, &path, deadline).await {
                Ok(()) => {
                    cache::touch(&path);
                    return Ok(path);
                }
                Err(WaitEnd::Timeout) => return Err(TranscodeError::Timeout(n)),
                Err(WaitEnd::Exited(Ok(()))) => {
                    // Stopped or ended without our segment: try again.
                }
                Err(WaitEnd::Exited(Err(e))) => {
                    self.fail_over(stream, owner, &job, &e);
                }
            }
            if Instant::now() > deadline {
                return Err(TranscodeError::Timeout(n));
            }
        }
    }

    /// An error if `owner` was replaced by a newer play session on its
    /// device.
    fn check_current(&self, owner: &Owner) -> Result<(), TranscodeError> {
        if self
            .inner
            .state
            .lock()
            .unwrap()
            .superseded
            .contains_key(owner)
        {
            return Err(TranscodeError::Failed("play session replaced".into()));
        }
        Ok(())
    }

    /// Record that `owner` is watching around `n`, so encodes for it keep
    /// running.
    fn note_demand(&self, dir: &Path, owner: &Owner, n: u32) {
        let st = self.inner.state.lock().unwrap();
        for j in st.jobs.iter().filter(|j| j.dir == dir && j.owner == owner) {
            j.demand(n);
        }
    }

    /// A running encode in `dir` that will reach `n` soon.
    fn joinable(&self, dir: &Path, n: u32) -> Option<Arc<Job>> {
        let st = self.inner.state.lock().unwrap();
        st.jobs
            .iter()
            .filter(|j| j.dir == dir && !j.finished() && !j.stop.load(Ordering::Relaxed))
            .find(|j| j.start <= n && n < j.next.load(Ordering::Relaxed) + JOIN_WINDOW)
            .cloned()
    }

    /// After a failed encode, move this file (and session) down a tier.
    fn fail_over(&self, stream: &Stream, owner: &Owner, job: &Job, err: &str) {
        let mut st = self.inner.state.lock().unwrap();
        let input = stream.spec.input.clone();
        match job.tier {
            Tier::Gpu(_) => {
                tracing::warn!(input = %input.display(), error = err, "GPU decode failed, decoding on the CPU");
                st.no_gpu_decode.insert(input);
                // The CPU-decode tier can use another encoder family (a
                // full VA-API chain falls back to CPU decode with QSV):
                // switch the session to it, in its own cache directory,
                // rather than mixing encoders in one.
                let next = self.preferred_tier(&stream.spec, &st).encoder_family();
                if next != job.tier.encoder_family() {
                    st.families
                        .insert((stream.key.clone(), owner.to_owned()), next);
                }
            }
            Tier::CpuDecode(_) => {
                tracing::warn!(input = %input.display(), error = err, "GPU encode failed, using the CPU");
                st.no_gpu.insert(input);
                st.families
                    .insert((stream.key.clone(), owner.to_owned()), "cpu");
            }
            Tier::Cpu => {
                tracing::error!(input = %input.display(), error = err, "transcode failed");
            }
        }
    }

    async fn acquire(&self, tier: Tier) -> Option<OwnedSemaphorePermit> {
        let sem = if tier.uses_gpu() {
            &self.inner.gpu
        } else {
            &self.inner.cpu
        };
        if let Ok(p) = sem.clone().try_acquire_owned() {
            return Some(p);
        }
        self.reclaim_paused(tier);
        sem.clone().acquire_owned().await.ok()
    }

    /// Every slot of `tier`'s kind is taken: stop a paused encode holding
    /// one (the one furthest ahead of its player). It is only a cache of
    /// segments nobody needs yet; when its player catches up, a new encode
    /// starts from there, as it would after a seek.
    fn reclaim_paused(&self, tier: Tier) {
        let st = self.inner.state.lock().unwrap();
        // Copies hold no slot.
        let holders = || {
            st.jobs
                .iter()
                .filter(|j| !j.video_copy && j.tier.uses_gpu() == tier.uses_gpu() && !j.finished())
        };
        // One is already stopping (the GPU-full check stopped it): its
        // slot is on the way.
        if holders().any(|j| j.stop.load(Ordering::Relaxed)) {
            return;
        }
        let ahead = holders()
            .filter(|j| j.paused.load(Ordering::Relaxed))
            .max_by_key(|j| {
                j.next
                    .load(Ordering::Relaxed)
                    .saturating_sub(j.wanted.load(Ordering::Relaxed))
            });
        if let Some(j) = ahead {
            tracing::info!(job = j.id, "slots full: stopping a paused encode");
            j.kill();
        }
    }

    /// Start an encode at segment `n`, first stopping this session's other
    /// encodes of the same stream (it seeked away from them).
    async fn start(
        &self,
        stream: &Stream,
        owner: &Owner,
        family: &'static str,
        tier: Tier,
        n: u32,
    ) -> Result<Arc<Job>, TranscodeError> {
        let dir = self.dir(stream, family);
        // One start at a time per stream: a player asks for the header
        // and the first segment (or retries) at once, and both requests
        // would otherwise start the same encode, the second killing the
        // first.
        let gate = self
            .inner
            .starting
            .lock()
            .unwrap()
            .entry(dir.clone())
            .or_default()
            .clone();
        let _starting = gate.lock().await;
        if let Some(j) = self.joinable(&dir, n) {
            return Ok(j);
        }
        let mine: Vec<Arc<Job>> = {
            let st = self.inner.state.lock().unwrap();
            st.jobs
                .iter()
                .filter(|j| j.dir == dir && j.owner == owner)
                .cloned()
                .collect()
        };
        for j in &mine {
            j.kill();
        }
        // Copies (remux) are cheap and don't take a slot.
        let permit = if family == "copy" {
            None
        } else {
            self.acquire(tier).await
        };
        // The device may have moved on while this waited for a slot.
        self.check_current(owner)?;
        // Someone else may have started what we need meanwhile.
        if let Some(j) = self.joinable(&dir, n) {
            return Ok(j);
        }
        tokio::fs::create_dir_all(&dir).await?;
        let ext = stream.spec.container.extension();
        let joiner = if matches!(stream.spec.video_out, VideoOut::Copy) {
            let gops = command::gop_dir(&dir, n);
            // Left over from a copy that was killed before cleaning up.
            let _ = tokio::fs::remove_dir_all(&gops).await;
            tokio::fs::create_dir_all(&gops).await?;
            Some(Joiner::new(
                &stream.spec.layout,
                n,
                gops,
                dir.join(format!("job-{n}.m3u8")),
                dir.clone(),
                ext,
            ))
        } else {
            None
        };
        let args = command::build(&stream.spec, tier, &self.inner.hw.toolbox, n, &dir);
        let (out, hdr) = match &stream.spec.video_out {
            VideoOut::Copy => ("copy".to_owned(), String::new()),
            VideoOut::None => ("audio only".to_owned(), String::new()),
            VideoOut::Encode { codec, hdr, .. } => (format!("{codec:?}"), format!("{hdr:?}")),
        };
        let vin = &stream.spec.video_in;
        // Enough to tell from the log why this tier was picked.
        tracing::info!(
            input = %stream.spec.input.display(),
            tier = tier.name(),
            segment = n,
            source = %format!("{} {}", vin.codec, vin.pix_fmt.as_deref().unwrap_or("?")),
            gpu_decodable = gpu_decodes(vin),
            output = %out,
            hdr = %hdr,
            qsv_map = ?self.inner.hw.toolbox.qsv_map,
            vaapi_sdr = ?self.inner.hw.toolbox.vaapi_sdr,
            "starting transcode"
        );
        tracing::debug!(args = ?args, "ffmpeg");
        let mut cmd = Command::new(&self.inner.ffmpeg);
        cmd.args(&args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let child = cmd.spawn().map_err(TranscodeError::Spawn)?;
        let job = Arc::new(Job {
            video_copy: matches!(stream.spec.video_out, VideoOut::Copy),
            audio_copy: !matches!(
                stream.spec.audio_out,
                Some(crate::decision::AudioTarget::Encode { .. })
            ),
            id: self.inner.ids.fetch_add(1, Ordering::Relaxed),
            owner: owner.to_owned(),
            dir: dir.clone(),
            tier,
            start: n,
            started: SystemTime::now(),
            next: AtomicU32::new(n),
            wanted: AtomicU32::new(n),
            last_demand: Mutex::new(Instant::now()),
            paused: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            stopped: Notify::new(),
            progress: Notify::new(),
            exit: Mutex::new(None),
        });
        self.inner.state.lock().unwrap().jobs.push(job.clone());
        {
            // Forget gates nobody is waiting on.
            let mut gates = self.inner.starting.lock().unwrap();
            gates.retain(|d, g| d == &dir || Arc::strong_count(g) > 1);
        }
        let me = self.clone();
        let count = stream.spec.layout.count();
        tokio::spawn({
            let job = job.clone();
            async move {
                me.supervise(job, child, permit, ext, count, joiner).await;
            }
        });
        Ok(job)
    }

    /// Watch an encode: track progress, stop it when it's not needed, and
    /// record how it ended.
    async fn supervise(
        &self,
        job: Arc<Job>,
        mut child: tokio::process::Child,
        permit: Option<OwnedSemaphorePermit>,
        ext: &'static str,
        count: u32,
        mut joiner: Option<Joiner>,
    ) {
        use tokio::io::AsyncReadExt;
        let mut stderr = child.stderr.take();
        let err_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(e) = stderr.as_mut() {
                let _ = e.read_to_end(&mut buf).await;
            }
            buf
        });
        let mut status = None;
        let mut join_error = None;
        let mut paused = false;
        loop {
            tokio::select! {
                s = child.wait() => { status = s.ok(); }
                () = job.stopped.notified() => {}
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
            // A copy: join the GOPs written so far into segments.
            if let Some(mut j) = joiner.take() {
                let finished = status.is_some_and(|s: std::process::ExitStatus| s.success());
                let (j, r) = tokio::task::spawn_blocking(move || {
                    let r = j.step(finished);
                    (j, r)
                })
                .await
                .unwrap_or_else(|e| panic!("joining GOPs: {e}"));
                joiner = Some(j);
                if let Err(e) = r {
                    tracing::error!(job = job.id, error = %e, "remux failed");
                    join_error = Some(e);
                    let _ = child.start_kill();
                    status = child.wait().await.ok();
                }
            }
            // Progress: everything up to `next` is on disk.
            let mut next = job.next.load(Ordering::Relaxed);
            let mut reached_cached = false;
            while next < count {
                let p = job.dir.join(format!("{next}.{ext}"));
                match std::fs::metadata(&p) {
                    Ok(m) => {
                        // Written before this encode started: we have
                        // caught up with an earlier encode's segments.
                        if m.modified().is_ok_and(|t| t < job.started) && next > job.start {
                            reached_cached = true;
                        }
                        next += 1;
                    }
                    Err(_) => break,
                }
            }
            if next != job.next.swap(next, Ordering::Relaxed) {
                job.progress.notify_waiters();
            }
            if status.is_some() {
                break;
            }
            let wanted = job.wanted.load(Ordering::Relaxed);
            let idle = job.last_demand.lock().unwrap().elapsed() > IDLE;
            if !paused && next > wanted + MAX_AHEAD {
                paused = signal(&child, "STOP").await;
                job.paused.store(paused, Ordering::Relaxed);
                if paused {
                    tracing::debug!(job = job.id, next, wanted, "pausing transcode");
                } else {
                    // No way to pause it: stop it, as a seek would.
                    job.stop.store(true, Ordering::Relaxed);
                }
            } else if paused && next <= wanted + RESUME_AHEAD {
                tracing::debug!(job = job.id, next, wanted, "resuming transcode");
                paused = !signal(&child, "CONT").await;
                job.paused.store(paused, Ordering::Relaxed);
            }
            if job.stop.load(Ordering::Relaxed) || idle || reached_cached {
                tracing::debug!(job = job.id, idle, reached_cached, "stopping transcode");
                job.stop.store(true, Ordering::Relaxed);
                let _ = child.start_kill();
                status = child.wait().await.ok();
                break;
            }
        }
        drop(permit);
        let stderr = err_task.await.unwrap_or_default();
        let stopped = job.stop.load(Ordering::Relaxed);
        let ok = stopped || status.is_some_and(|s| s.success());
        let result = if let Some(e) = join_error {
            Err(e)
        } else if ok {
            Ok(())
        } else {
            let text = String::from_utf8_lossy(&stderr);
            let tail: Vec<&str> = text.lines().rev().take(6).collect();
            Err(tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
        };
        if let Err(e) = &result {
            tracing::warn!(job = job.id, tier = job.tier.name(), error = %e, "transcode failed");
        }
        // Clean up this encode's partial segment and its own playlist,
        // leaving alone anything another running encode is writing.
        {
            let st = self.inner.state.lock().unwrap();
            let next = job.next.load(Ordering::Relaxed);
            for n in job.start..=next {
                let others_writing = st.jobs.iter().any(|j| {
                    j.id != job.id
                        && j.dir == job.dir
                        && !j.finished()
                        && j.start <= n
                        && n <= j.next.load(Ordering::Relaxed)
                });
                if !others_writing {
                    let _ = std::fs::remove_file(job.dir.join(format!("{n}.{ext}.tmp")));
                }
            }
            let others_same_start = st.jobs.iter().any(|j| {
                j.id != job.id && j.dir == job.dir && j.start == job.start && !j.finished()
            });
            if !others_same_start {
                let _ = std::fs::remove_file(job.dir.join(format!("job-{}.m3u8", job.start)));
                if joiner.is_some() {
                    let _ = std::fs::remove_dir_all(command::gop_dir(&job.dir, job.start));
                }
            }
        }
        *job.exit.lock().unwrap() = Some(result);
        job.progress.notify_waiters();
        self.inner
            .state
            .lock()
            .unwrap()
            .jobs
            .retain(|j| j.id != job.id);
    }

    async fn wait_for(&self, job: &Job, path: &Path, deadline: Instant) -> Result<(), WaitEnd> {
        loop {
            let notified = job.progress.notified();
            if path.exists() {
                return Ok(());
            }
            if let Some(r) = job.exit.lock().unwrap().clone() {
                return if path.exists() {
                    Ok(())
                } else {
                    Err(WaitEnd::Exited(r))
                };
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(WaitEnd::Timeout);
            }
            let _ = tokio::time::timeout(left.min(Duration::from_millis(250)), notified).await;
        }
    }

    /// Stop everything a play session (or, by its id, a device) is
    /// running.
    pub fn stop_owner(&self, owner: &Owner) {
        let mut st = self.inner.state.lock().unwrap();
        let session = st.devices.get(owner).cloned();
        let owners = [Some(owner.to_owned()), session];
        for j in st
            .jobs
            .iter()
            .filter(|j| owners.contains(&Some(j.owner.clone())))
        {
            j.kill();
        }
        st.families
            .retain(|(_, o), _| !owners.contains(&Some(o.clone())));
        st.devices.retain(|d, o| d != owner && o != owner);
    }

    /// Running encodes.
    #[must_use]
    pub fn jobs(&self) -> Vec<JobInfo> {
        let st = self.inner.state.lock().unwrap();
        st.jobs
            .iter()
            .map(|j| JobInfo {
                owner: j.owner.clone(),
                tier: j.tier.name(),
                start_segment: j.start,
                next_segment: j.next.load(Ordering::Relaxed),
                input: j.dir.clone(),
                video_direct: j.video_copy,
                audio_direct: j.audio_copy,
            })
            .collect()
    }

    /// Trim the cache to its budget. Run it now and then.
    pub async fn evict(&self) -> u64 {
        let busy: HashSet<PathBuf> = self
            .inner
            .state
            .lock()
            .unwrap()
            .jobs
            .iter()
            // A copy's GOP files live in a directory of their own.
            .flat_map(|j| [j.dir.clone(), command::gop_dir(&j.dir, j.start)])
            .collect();
        let root = self.inner.root.clone();
        let budget = self.inner.cfg.cache_max_gb.saturating_mul(1_000_000_000);
        tokio::task::spawn_blocking(move || cache::evict(&root, budget, &busy))
            .await
            .unwrap_or(0)
    }

    /// Evict every ten minutes, forever.
    pub fn spawn_eviction(&self) {
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                let freed = me.evict().await;
                if freed > 0 {
                    tracing::info!(freed_mb = freed / 1_000_000, "trimmed transcode cache");
                }
                tokio::time::sleep(Duration::from_secs(600)).await;
            }
        });
    }
}

enum WaitEnd {
    Timeout,
    Exited(Result<(), String>),
}

/// Whether a CPU encode of `spec` keeps up with playback: H.264 does;
/// HEVC and AV1 at video sizes don't on a home server's CPU.
fn cpu_keeps_up(spec: &EncodeSpec) -> bool {
    match &spec.video_out {
        VideoOut::Copy | VideoOut::None => true,
        VideoOut::Encode { codec, .. } => *codec == crate::types::VideoCodec::H264,
    }
}

/// Send `child` a signal by name (`STOP`, `CONT`) through the shell's
/// `kill`. True if it was sent.
async fn signal(child: &tokio::process::Child, name: &str) -> bool {
    let Some(pid) = child.id() else {
        return false;
    };
    Command::new("sh")
        .arg("-c")
        .arg(format!("kill -{name} {pid}"))
        .status()
        .await
        .is_ok_and(|s| s.success())
}
