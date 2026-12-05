//! Making one video's tile sets: reuse tiles an old Jellyfin left behind,
//! or take thumbnails with ffmpeg (VA-API decode on the Arc, the CPU
//! otherwise) and lay them out in tiles.
//!
//! Two passes per width. The first decodes the video at idle priority,
//! keeps one frame per interval, scales it down on the GPU and writes it as
//! a JPEG; HDR is tone mapped on the CPU after scaling, where a 320-pixel
//! frame costs nothing. The second joins the thumbnails into tiles with
//! ffmpeg's `tile` filter. Counting the thumbnails between the passes gives
//! the exact `ThumbnailCount` clients need.

use std::path::{Path, PathBuf};

use jf_core::config::TrickplayConfig;
use jf_core::id::JfId;
use jf_core::media::{MediaInfo, MediaStream};
use jf_db::{TrickplayCandidate, TrickplayInfo};
use jf_transcode::Hardware;
use jf_transcode::command::CpuTonemap;
use tokio::process::Command;

#[cfg(test)]
use crate::set_dir;
use crate::{item_dir, set_name};

/// Where a video's tiles came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Thumbs {
    /// Made now; `gpu` when VA-API decoded it.
    Made { gpu: bool },
    /// Copied (or kept) from an existing tile folder.
    Reused(PathBuf),
}

/// Makes tile sets. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Generator {
    ffmpeg: PathBuf,
    root: PathBuf,
    cfg: TrickplayConfig,
    /// The render node, when VA-API decoding is to be used.
    render_node: Option<PathBuf>,
    cpu_tonemap: CpuTonemap,
    /// `ionice -c 3 nice -n 19`, as far as this machine has them.
    low_priority: Vec<String>,
    /// Mount points where saving beside the media failed as read-only,
    /// e.g. a `:ro` container mount. A library imported with "save
    /// trickplay with media" then keeps its tiles in the data folder
    /// without trying (and warning) for every item. Keyed by mount, not
    /// device: a read-only and a writable bind of one filesystem differ.
    read_only_media: std::sync::Arc<std::sync::Mutex<std::collections::HashSet<PathBuf>>>,
}

impl Generator {
    /// `root` is where tile sets are kept (`<data_dir>/trickplay`).
    #[must_use]
    pub fn new(ffmpeg: PathBuf, root: PathBuf, cfg: TrickplayConfig, hw: &Hardware) -> Self {
        let render_node = (cfg.hw_decode && hw.accel.is_some())
            .then(|| hw.toolbox.render_node.clone())
            .filter(|p| !p.as_os_str().is_empty());
        let works = |cmd: &str, args: &[&str]| {
            std::process::Command::new(cmd)
                .args(args)
                .arg("true")
                .output()
                .is_ok_and(|o| o.status.success())
        };
        let mut low_priority = Vec::new();
        if works("ionice", &["-c", "3"]) {
            low_priority.extend(["ionice", "-c", "3"].map(String::from));
        }
        if works("nice", &["-n", "19"]) {
            low_priority.extend(["nice", "-n", "19"].map(String::from));
        }
        Self {
            ffmpeg,
            root,
            cfg,
            render_node,
            cpu_tonemap: hw.toolbox.cpu_tonemap,
            low_priority,
            read_only_media: std::sync::Arc::default(),
        }
    }

    /// The mount holding a media file: the longest mount point (from
    /// `/proc/self/mounts`, read once) that is a prefix of its path. Without
    /// that list, the file's own folder, so nothing beyond it is affected.
    fn media_dev(path: &str) -> Option<PathBuf> {
        static MOUNTS: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
        let mounts = MOUNTS.get_or_init(|| {
            std::fs::read_to_string("/proc/self/mounts")
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.split_whitespace().nth(1))
                // Spaces in mount points are written as `\040`.
                .map(|m| PathBuf::from(m.replace("\\040", " ")))
                .collect()
        });
        let p = Path::new(path);
        mounts
            .iter()
            .filter(|m| p.starts_with(m))
            .max_by_key(|m| m.as_os_str().len())
            .cloned()
            .or_else(|| p.parent().map(Path::to_path_buf))
    }

    /// Whether tiles go beside this item's media: the library asks for it
    /// and its filesystem hasn't turned out to be read-only.
    fn beside_media(&self, c: &TrickplayCandidate) -> bool {
        c.save_with_media
            && Self::media_dev(&c.path).is_none_or(|d| {
                !self
                    .read_only_media
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .contains(&d)
            })
    }

    /// Log a failed save beside the media; a read-only filesystem is
    /// remembered and logged once.
    fn beside_failed(&self, c: &TrickplayCandidate, dir: &Path, e: &std::io::Error) {
        let read_only =
            e.kind() == std::io::ErrorKind::ReadOnlyFilesystem || e.raw_os_error() == Some(30); // EROFS
        if read_only && let Some(d) = Self::media_dev(&c.path) {
            let new = self
                .read_only_media
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(d);
            if new {
                tracing::info!(
                    dir = %dir.display(),
                    "media is mounted read-only; trickplay for this library stays in the data folder"
                );
            }
            return;
        }
        tracing::warn!(dir = %dir.display(), error = %e, "can't save trickplay beside the media; keeping it in the data folder");
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Thumbnails stop at least this long apart (upstream's minimum).
    #[must_use]
    pub fn interval_ms(&self) -> i64 {
        i64::from(self.cfg.interval_ms.max(1000))
    }

    /// Make (or reuse) every configured width of a video.
    ///
    /// # Errors
    /// Why no tile set could be made.
    pub async fn run(
        &self,
        c: &TrickplayCandidate,
    ) -> Result<(Vec<TrickplayInfo>, Thumbs), String> {
        if is_disc_image(&c.path) {
            return Err(DISC_IMAGE.to_owned());
        }
        let info: MediaInfo = c
            .media_info
            .clone()
            .and_then(|m| serde_json::from_value(m).ok())
            .ok_or("no stream info")?;
        let video = info
            .streams
            .iter()
            .find(|s| s.kind == "Video" && s.width.is_some())
            .ok_or("no video stream")?;
        let mut sets = Vec::new();
        let mut how = None;
        let mut widths = self.cfg.widths.clone();
        widths.sort_unstable();
        widths.dedup();
        for want in widths {
            let (w, h) = thumb_size(video, i64::from(want)).ok_or("video has no size")?;
            if sets.iter().any(|s: &TrickplayInfo| s.width == w) {
                continue; // two settings above the video's own width
            }
            // A replaced file: tiles on disk show the old one.
            if !c.changed
                && let Some((set, from)) = self.reuse(c, w).await
            {
                sets.push(set);
                how.get_or_insert(Thumbs::Reused(from));
                continue;
            }
            let (set, gpu) = self.make(c, video, w, h).await?;
            sets.push(set);
            how = Some(Thumbs::Made { gpu });
        }
        Ok((sets, how.unwrap_or(Thumbs::Made { gpu: false })))
    }

    /// Tiles of this width already on disk: in our own folder, next to the
    /// media (`movie.trickplay/`, upstream's "save with media"), or in an
    /// old Jellyfin's `data/trickplay`. Copied into our folder.
    async fn reuse(&self, c: &TrickplayCandidate, width: i64) -> Option<(TrickplayInfo, PathBuf)> {
        let name = set_name(width, tw(&self.cfg), th(&self.cfg));
        let ours = item_dir(&self.root, c.id).join(&name);
        let mut places = vec![
            ours.clone(),
            Path::new(&c.path).with_extension("trickplay").join(&name),
        ];
        places.extend(
            self.cfg
                .import_dirs
                .iter()
                .map(|d| item_dir(d, c.id).join(&name)),
        );
        for from in places {
            let Some(set) = read_set(&from, width, &self.cfg, c.run_time_ticks) else {
                continue;
            };
            let beside = crate::media_dir(&c.path).join(&name);
            let with_media = self.beside_media(c);
            let (want, other) = if with_media {
                (&beside, &ours)
            } else {
                (&ours, &beside)
            };
            if from == *want {
                return Some((set, from));
            }
            if from == *other {
                // Ours, in the wrong place for the library's setting: move
                // it, or leave it where it is (still served) when the media
                // is read-only.
                if let Err(e) = crate::place_set(&from, want).await {
                    if with_media {
                        self.beside_failed(c, want, &e);
                    } else {
                        tracing::warn!(from = %from.display(), to = %want.display(), error = %e, "moving trickplay tiles");
                    }
                }
                return Some((set, from));
            }
            // An imported set: copy it into the data folder, then beside the
            // media when the library keeps tiles there.
            if let Err(e) = copy_set(&from, &ours, &self.root, c.id).await {
                tracing::warn!(from = %from.display(), error = %e, "copying trickplay tiles");
                continue;
            }
            if with_media && let Err(e) = crate::place_set(&ours, &beside).await {
                self.beside_failed(c, &beside, &e);
            }
            return Some((set, from));
        }
        None
    }

    async fn make(
        &self,
        c: &TrickplayCandidate,
        video: &MediaStream,
        w: i64,
        h: i64,
    ) -> Result<(TrickplayInfo, bool), String> {
        let work = self.root.join(".work").join(c.id.to_n());
        let _ = tokio::fs::remove_dir_all(&work).await;
        let thumbs = work.join("thumbs");
        let tiles = work.join("tiles");
        for d in [&thumbs, &tiles] {
            tokio::fs::create_dir_all(d)
                .await
                .map_err(|e| format!("creating {}: {e}", d.display()))?;
        }
        let result = async {
            let input = Path::new(&c.path);
            let mut gpu = false;
            let mut last = String::new();
            // The GPU first; then the CPU on keyframes only (decoding every
            // frame of a 4K HEVC film on the CPU takes longer than the
            // film); then every frame, for files whose keyframes aren't
            // flagged and give nothing.
            let attempts = [
                (true, self.cfg.keyframes_only),
                (false, true),
                (false, false),
            ];
            for (on_gpu, keyframes) in attempts {
                if on_gpu && self.render_node.is_none() {
                    continue;
                }
                if !last.is_empty() && is_unreadable(&last) {
                    break; // no point decoding a file ffmpeg can't open
                }
                let args =
                    self.extract_args(input, video, w, h, (on_gpu, keyframes), &thumbs.join("%08d.jpg"));
                let r = match self.ffmpeg_run(&args).await {
                    Ok(()) if count_jpegs(&thumbs) == 0 => Err("ffmpeg made no thumbnails".to_owned()),
                    r => r,
                };
                match r {
                    Ok(()) => {
                        gpu = on_gpu;
                        last.clear();
                        break;
                    }
                    Err(e) => {
                        tracing::debug!(path = %c.path, gpu = on_gpu, keyframes, error = %e, "trickplay attempt failed");
                        last = e;
                        clear_dir(&thumbs).await;
                    }
                }
            }
            if !last.is_empty() {
                return Err(last);
            }
            let count = count_jpegs(&thumbs);
            let first = thumbs.join("00000001.jpg");
            let height = imagesize::size(&first)
                .map(|s| s.height as i64)
                .unwrap_or(h);
            self.ffmpeg_run(&self.tile_args(&thumbs.join("%08d.jpg"), &tiles.join("%d.jpg")))
                .await?;
            let interval = self.interval_ms();
            let mut set = TrickplayInfo {
                width: w,
                height,
                tile_width: tw(&self.cfg),
                tile_height: th(&self.cfg),
                thumbnail_count: count as i64,
                interval_ms: interval,
                bandwidth: 0,
            };
            set.bandwidth = bandwidth(&tiles, &set);
            if count_jpegs(&tiles) as i64 != crate::tile_count(&set) {
                return Err("ffmpeg made the wrong number of tiles".to_owned());
            }
            let name = set_name(w, set.tile_width, set.tile_height);
            let ours = item_dir(&self.root, c.id).join(&name);
            if self.beside_media(c) {
                let beside = crate::media_dir(&c.path).join(&name);
                match crate::place_set(&tiles, &beside).await {
                    Ok(()) => {
                        // Served from beside the media now.
                        let _ = tokio::fs::remove_dir_all(&ours).await;
                        return Ok((set, gpu));
                    }
                    Err(e) => self.beside_failed(c, &beside, &e),
                }
            }
            crate::place_set(&tiles, &ours)
                .await
                .map_err(|e| format!("moving tiles to {}: {e}", ours.display()))?;
            Ok((set, gpu))
        }
        .await;
        let _ = tokio::fs::remove_dir_all(&work).await;
        result
    }

    /// The first pass: one scaled JPEG per interval.
    fn extract_args(
        &self,
        input: &Path,
        v: &MediaStream,
        w: i64,
        h: i64,
        (gpu, keyframes): (bool, bool),
        out: &Path,
    ) -> Vec<String> {
        let mut a: Vec<String> = Vec::new();
        let mut push = |xs: &[&str]| a.extend(xs.iter().map(|x| (*x).to_owned()));
        push(&["-hide_banner", "-nostdin", "-loglevel", "error", "-y"]);
        let render = self
            .render_node
            .as_ref()
            .map(|r| r.to_string_lossy().into_owned())
            .unwrap_or_default();
        if gpu {
            push(&[
                "-init_hw_device",
                &format!("vaapi=va:{render},driver=iHD"),
                "-hwaccel",
                "vaapi",
                "-hwaccel_output_format",
                "vaapi",
                "-hwaccel_device",
                "va",
            ]);
        }
        if keyframes {
            push(&["-skip_frame", "nokey"]);
        }
        let input = input.to_string_lossy();
        push(&[
            "-i", &input,
            // The first real video stream (not cover art): a stored
            // absolute index can point elsewhere (AVI, external tracks).
            "-map", "0:V:0", "-an", "-sn", "-dn",
        ]);
        let hdr = is_hdr(v);
        let mut f = vec![format!("fps=1000/{}", self.interval_ms())];
        if gpu {
            let (vf, sf) = if hdr {
                ("p010", "p010le")
            } else {
                ("nv12", "nv12")
            };
            f.push(format!("scale_vaapi=w={w}:h={h}:format={vf}"));
            f.push(format!("hwdownload,format={sf}"));
        } else {
            f.push(format!("scale=w={w}:h={h}:flags=bicubic"));
        }
        if hdr {
            let trc = match v.color_transfer.as_deref() {
                Some("arib-std-b67") => "arib-std-b67",
                _ => "smpte2084",
            };
            f.push(format!(
                "setparams=color_primaries=bt2020:color_trc={trc}:colorspace=bt2020nc"
            ));
            match self.cpu_tonemap {
                CpuTonemap::Tonemapx => f.push(
                    "tonemapx=tonemap=bt2390:desat=0:peak=100:t=bt709:m=bt709:p=bt709:format=yuv420p"
                        .to_owned(),
                ),
                CpuTonemap::Zscale => f.push(
                    "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,\
                     tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv"
                        .to_owned(),
                ),
                CpuTonemap::None => {}
            }
        }
        f.push("format=yuvj420p".to_owned());
        let q = self.cfg.jpeg_qscale.clamp(2, 31).to_string();
        let out = out.to_string_lossy();
        push(&["-vf", &f.join(","), "-fps_mode", "passthrough", "-q:v", &q]);
        push(&["-f", "image2", "-start_number", "1", &out]);
        a
    }

    /// The second pass: thumbnails into tiles, numbered from 0.
    fn tile_args(&self, thumbs: &Path, out: &Path) -> Vec<String> {
        let q = self.cfg.jpeg_qscale.clamp(2, 31).to_string();
        [
            "-hide_banner",
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-framerate",
            "1",
            "-start_number",
            "1",
            "-i",
            &thumbs.to_string_lossy(),
            "-vf",
            &format!("tile={}x{}", tw(&self.cfg), th(&self.cfg)),
            "-q:v",
            &q,
            "-f",
            "image2",
            "-start_number",
            "0",
            &out.to_string_lossy(),
        ]
        .map(String::from)
        .to_vec()
    }

    async fn ffmpeg_run(&self, args: &[String]) -> Result<(), String> {
        let mut cmd = match self.low_priority.first() {
            Some(first) => {
                let mut c = Command::new(first);
                c.args(&self.low_priority[1..]).arg(&self.ffmpeg);
                c
            }
            None => Command::new(&self.ffmpeg),
        };
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let out = cmd
            .output()
            .await
            .map_err(|e| format!("running ffmpeg: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = err.lines().rev().take(3).collect();
        Err(format!(
            "ffmpeg failed: {}",
            tail.into_iter().rev().collect::<Vec<_>>().join(" / ")
        ))
    }
}

fn tw(cfg: &TrickplayConfig) -> i64 {
    i64::from(cfg.tile_width.max(1))
}

fn th(cfg: &TrickplayConfig) -> i64 {
    i64::from(cfg.tile_height.max(1))
}

fn is_hdr(v: &MediaStream) -> bool {
    matches!(
        v.color_transfer.as_deref(),
        Some("smpte2084" | "arib-std-b67")
    )
}

fn even(x: i64) -> i64 {
    (x / 2 * 2).max(2)
}

/// Thumbnail size for a wanted width: never wider than the video (as
/// upstream), even, and the shape of the picture as displayed.
fn thumb_size(v: &MediaStream, want: i64) -> Option<(i64, i64)> {
    let (vw, vh) = (i64::from(v.width?), i64::from(v.height?));
    if vw <= 0 || vh <= 0 {
        return None;
    }
    let dar = v
        .aspect_ratio
        .as_deref()
        .and_then(|a| {
            let (x, y) = a.split_once(':')?;
            let (x, y): (f64, f64) = (x.trim().parse().ok()?, y.trim().parse().ok()?);
            (x > 0.0 && y > 0.0).then_some(x / y)
        })
        .unwrap_or(vw as f64 / vh as f64);
    let w = even(want.min(vw));
    let h = even((w as f64 / dar).round() as i64);
    Some((w, h))
}

fn jpegs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg")))
                .collect()
        })
        .unwrap_or_default()
}

fn count_jpegs(dir: &Path) -> usize {
    jpegs(dir).len()
}

async fn clear_dir(dir: &Path) {
    let _ = tokio::fs::remove_dir_all(dir).await;
    let _ = tokio::fs::create_dir_all(dir).await;
}

/// Upstream's bandwidth: the biggest tile's bits per second of video.
fn bandwidth(dir: &Path, set: &TrickplayInfo) -> i64 {
    let per = (set.tile_width * set.tile_height).max(1) as f64;
    let secs = set.interval_ms as f64 / 1000.0;
    jpegs(dir)
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| (m.len() as f64 * 8.0 / per / secs).ceil() as i64)
        .max()
        .unwrap_or(0)
}

/// A tile folder's set, if it holds tiles numbered from 0 of this width.
/// Its thumbnail count is not stored, so it comes from the run time,
/// within what the number of tiles allows.
fn read_set(
    dir: &Path,
    width: i64,
    cfg: &TrickplayConfig,
    run_time_ticks: i64,
) -> Option<TrickplayInfo> {
    let files = jpegs(dir);
    if files.is_empty() {
        return None;
    }
    let tiles = (0..)
        .take_while(|i| dir.join(format!("{i}.jpg")).is_file())
        .count() as i64;
    if tiles == 0 || tiles != files.len() as i64 {
        return None;
    }
    let (cols, rows) = (tw(cfg), th(cfg));
    let size = imagesize::size(dir.join("0.jpg")).ok()?;
    if size.width as i64 != width * cols {
        return None;
    }
    let interval = i64::from(cfg.interval_ms.max(1000));
    let per = cols * rows;
    let expected = (run_time_ticks / 10_000 / interval).max(1);
    let count = expected.clamp((tiles - 1) * per + 1, tiles * per);
    let mut set = TrickplayInfo {
        width,
        height: (size.height as i64 / rows).max(1),
        tile_width: cols,
        tile_height: rows,
        thumbnail_count: count,
        interval_ms: interval,
        bandwidth: 0,
    };
    set.bandwidth = bandwidth(dir, &set);
    Some(set)
}

/// Copy a tile folder into ours, through a work folder so a half-copied
/// set is never served.
const DISC_IMAGE: &str = "disc image; not supported";

/// A Blu-ray or DVD image: ffmpeg can't read it as a file (Jellyfin plays
/// these through `bluray:` and skips them for trickplay too).
fn is_disc_image(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("iso") || e.eq_ignore_ascii_case("img"))
}

/// ffmpeg couldn't open the input at all (a corrupt or truncated file).
fn is_unreadable(error: &str) -> bool {
    error.contains("Error opening input")
}

/// A failure not worth a warning: the file can't be read, or is a disc
/// image. It is remembered like any other, so it isn't tried again until
/// the file changes.
#[must_use]
pub fn quiet_failure(error: &str) -> bool {
    error == DISC_IMAGE || is_unreadable(error)
}

async fn copy_set(from: &Path, to: &Path, root: &Path, item: JfId) -> std::io::Result<()> {
    let work = root.join(".work").join(format!("{}-copy", item.to_n()));
    let _ = tokio::fs::remove_dir_all(&work).await;
    tokio::fs::create_dir_all(&work).await?;
    for f in jpegs(from) {
        if let Some(name) = f.file_name() {
            tokio::fs::copy(&f, work.join(name)).await?;
        }
    }
    let _ = tokio::fs::remove_dir_all(to).await;
    if let Some(p) = to.parent() {
        tokio::fs::create_dir_all(p).await?;
    }
    let r = tokio::fs::rename(&work, to).await;
    if r.is_err() {
        let _ = tokio::fs::remove_dir_all(&work).await;
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use jf_transcode::command::CpuTonemap;

    fn stream(w: i32, h: i32, dar: Option<&str>) -> MediaStream {
        serde_json::from_value(serde_json::json!({
            "Type": "Video", "Index": 0, "Width": w, "Height": h, "AspectRatio": dar,
        }))
        .unwrap()
    }

    #[test]
    fn sizes() {
        assert_eq!(
            thumb_size(&stream(1920, 1080, Some("16:9")), 320),
            Some((320, 180))
        );
        // Anamorphic DVD: 720x480 shown at 16:9.
        assert_eq!(
            thumb_size(&stream(720, 480, Some("16:9")), 320),
            Some((320, 180))
        );
        // Narrower than asked: the video's width.
        assert_eq!(thumb_size(&stream(241, 100, None), 320), Some((240, 100)));
        assert_eq!(thumb_size(&stream(3840, 1608, None), 320), Some((320, 134)));
    }

    fn generator(render: bool) -> Generator {
        Generator {
            ffmpeg: "ffmpeg".into(),
            root: "/data/trickplay".into(),
            cfg: TrickplayConfig {
                keyframes_only: render,
                ..TrickplayConfig::default()
            },
            render_node: render.then(|| "/dev/dri/renderD128".into()),
            cpu_tonemap: CpuTonemap::Tonemapx,
            low_priority: Vec::new(),
            read_only_media: std::sync::Arc::default(),
        }
    }

    #[test]
    fn gpu_command() {
        let mut v = stream(3840, 2160, Some("16:9"));
        v.color_transfer = Some("smpte2084".into());
        v.index = 1;
        let a = generator(true)
            .extract_args(
                Path::new("/m/a.mkv"),
                &v,
                320,
                180,
                (true, true),
                Path::new("/w/%08d.jpg"),
            )
            .join(" ");
        assert!(a.contains("-init_hw_device vaapi=va:/dev/dri/renderD128,driver=iHD -hwaccel vaapi -hwaccel_output_format vaapi -hwaccel_device va -skip_frame nokey -i /m/a.mkv -map 0:V:0 "), "{a}");
        assert!(a.contains("-vf fps=1000/10000,scale_vaapi=w=320:h=180:format=p010,hwdownload,format=p010le,setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc,tonemapx="), "{a}");
        assert!(
            a.ends_with(
                "format=yuvj420p -fps_mode passthrough -q:v 4 -f image2 -start_number 1 /w/%08d.jpg"
            ),
            "{a}"
        );
    }

    #[test]
    fn cpu_command_takes_keyframes() {
        let v = stream(1920, 1080, None);
        let a = generator(false)
            .extract_args(
                Path::new("/m/a.mkv"),
                &v,
                320,
                180,
                (false, true),
                Path::new("/w/%08d.jpg"),
            )
            .join(" ");
        assert!(!a.contains("vaapi"), "{a}");
        assert!(a.contains("-skip_frame nokey -i /m/a.mkv"), "{a}");
        assert!(
            a.contains("-vf fps=1000/10000,scale=w=320:h=180:flags=bicubic,format=yuvj420p"),
            "{a}"
        );
    }

    fn have_ffmpeg() -> bool {
        std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// The whole thing on a generated clip, on the CPU: 95 s at one
    /// thumbnail per 10 s in 2x2 tiles.
    #[tokio::test]
    async fn makes_tiles_from_a_clip() {
        if !have_ffmpeg() {
            eprintln!("no ffmpeg; skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("clip.mkv");
        let ok = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=24",
                "-t",
                "95",
            ])
            .args(["-c:v", "libx264", "-g", "48", "-preset", "ultrafast"])
            .arg(&clip)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let probe = jf_core::media::MediaInfo {
            streams: vec![stream(640, 360, Some("16:9"))],
            ..Default::default()
        };
        let root = dir.path().join("trickplay");
        let cfg = TrickplayConfig {
            tile_width: 2,
            tile_height: 2,
            ..TrickplayConfig::default()
        };
        let g = Generator::new(
            "ffmpeg".into(),
            root.clone(),
            cfg,
            &Hardware::cpu_only(CpuTonemap::None),
        );
        let id = JfId::new_random();
        let c = TrickplayCandidate {
            id,
            path: clip.to_string_lossy().into_owned(),
            run_time_ticks: 95 * 10_000_000,
            media_info: Some(serde_json::to_value(&probe).unwrap()),
            changed: false,
            save_with_media: false,
        };
        let (sets, how) = g.run(&c).await.unwrap();
        assert_eq!(how, Thumbs::Made { gpu: false });
        assert_eq!(sets.len(), 1);
        let s = sets[0];
        assert_eq!(
            (s.width, s.height, s.tile_width, s.tile_height),
            (320, 180, 2, 2)
        );
        assert!((9..=10).contains(&s.thumbnail_count), "{s:?}");
        assert!(s.bandwidth > 0);
        let set = set_dir(&root, id, 320, 2, 2);
        assert_eq!(count_jpegs(&set) as i64, crate::tile_count(&s));
        let tile = imagesize::size(set.join("0.jpg")).unwrap();
        assert_eq!((tile.width, tile.height), (640, 360));
        assert!(!root.join(".work").join(id.to_n()).exists());

        // A second run finds the tiles already there.
        let (again, how) = g.run(&c).await.unwrap();
        assert_eq!(how, Thumbs::Reused(set.clone()));
        assert_eq!(again[0].height, 180);
        assert_eq!(again[0].thumbnail_count, s.thumbnail_count.clamp(9, 12));
        // Unless the file was replaced since: then they're made again.
        let replaced = TrickplayCandidate {
            changed: true,
            ..c.clone()
        };
        let (_, how) = g.run(&replaced).await.unwrap();
        assert_eq!(how, Thumbs::Made { gpu: false });

        // Another item's tiles in an old Jellyfin's folder are copied.
        let old = dir.path().join("old");
        let other = JfId::new_random();
        let old_set = set_dir(&old, other, 320, 2, 2);
        std::fs::create_dir_all(&old_set).unwrap();
        for f in jpegs(&set) {
            std::fs::copy(&f, old_set.join(f.file_name().unwrap())).unwrap();
        }
        let g2 = Generator::new(
            "ffmpeg".into(),
            root.clone(),
            TrickplayConfig {
                tile_width: 2,
                tile_height: 2,
                import_dirs: vec![old.clone()],
                ..TrickplayConfig::default()
            },
            &Hardware::cpu_only(CpuTonemap::None),
        );
        let (sets, how) = g2
            .run(&TrickplayCandidate {
                id: other,
                ..c.clone()
            })
            .await
            .unwrap();
        assert_eq!(how, Thumbs::Reused(old_set));
        assert_eq!(sets[0].width, 320);
        assert_eq!(
            count_jpegs(&set_dir(&root, other, 320, 2, 2)),
            count_jpegs(&set)
        );

        // With "save with media", an imported set lands beside the video.
        let third = JfId::new_random();
        let third_old = set_dir(&old, third, 320, 2, 2);
        std::fs::create_dir_all(&third_old).unwrap();
        for f in jpegs(&set) {
            std::fs::copy(&f, third_old.join(f.file_name().unwrap())).unwrap();
        }
        let with_media = TrickplayCandidate {
            id: third,
            save_with_media: true,
            ..c.clone()
        };
        let (_, how) = g2.run(&with_media).await.unwrap();
        assert_eq!(how, Thumbs::Reused(third_old));
        let beside = crate::media_dir(&c.path).join("320 - 2x2");
        assert_eq!(count_jpegs(&beside), count_jpegs(&set));
        assert!(!set_dir(&root, third, 320, 2, 2).exists());
        // And a set already in the data folder moves there too.
        let n = count_jpegs(&set);
        std::fs::remove_dir_all(&beside).unwrap();
        let (_, how) = g
            .run(&TrickplayCandidate {
                save_with_media: true,
                ..c.clone()
            })
            .await
            .unwrap();
        assert_eq!(how, Thumbs::Reused(set.clone()));
        assert_eq!(count_jpegs(&beside), n);
        assert!(!set.exists());

        // Once the media's filesystem has turned out read-only, a "save
        // with media" library keeps its tiles in the data folder and
        // doesn't try again.
        let fourth = JfId::new_random();
        let fourth_old = set_dir(&old, fourth, 320, 2, 2);
        std::fs::create_dir_all(&fourth_old).unwrap();
        for f in jpegs(&beside) {
            std::fs::copy(&f, fourth_old.join(f.file_name().unwrap())).unwrap();
        }
        std::fs::remove_dir_all(&beside).unwrap();
        g2.read_only_media
            .lock()
            .unwrap()
            .insert(Generator::media_dev(&c.path).unwrap());
        let (_, how) = g2
            .run(&TrickplayCandidate {
                id: fourth,
                save_with_media: true,
                ..c.clone()
            })
            .await
            .unwrap();
        assert_eq!(how, Thumbs::Reused(fourth_old));
        assert!(!beside.exists());
        assert_eq!(count_jpegs(&set_dir(&root, fourth, 320, 2, 2)), n);
    }

    /// An AVI whose stored stream index points past its streams (as on
    /// kenmore's "The Coroner"), a corrupt file and a disc image.
    #[tokio::test]
    async fn awkward_files() {
        if !have_ffmpeg() {
            eprintln!("no ffmpeg; skipped");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let avi = dir.path().join("ep.avi");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=25"])
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=640x360:rate=25",
                "-t",
                "25",
            ])
            .args(["-map", "0:a", "-map", "1:v", "-c:v", "mpeg4", "-c:a", "mp3"])
            .arg(&avi)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let mut v = stream(640, 360, None);
        v.index = 2;
        let probe = jf_core::media::MediaInfo {
            streams: vec![v],
            ..Default::default()
        };
        let g = Generator::new(
            "ffmpeg".into(),
            dir.path().join("trickplay"),
            TrickplayConfig {
                tile_width: 2,
                tile_height: 2,
                ..TrickplayConfig::default()
            },
            &Hardware::cpu_only(CpuTonemap::None),
        );
        let c = TrickplayCandidate {
            id: JfId::new_random(),
            path: avi.to_string_lossy().into_owned(),
            run_time_ticks: 25 * 10_000_000,
            media_info: Some(serde_json::to_value(&probe).unwrap()),
            changed: false,
            save_with_media: false,
        };
        let (sets, _) = g.run(&c).await.unwrap();
        assert!(sets[0].thumbnail_count >= 2, "{sets:?}");

        let bad = dir.path().join("bad.mkv");
        std::fs::write(&bad, b"not a video at all").unwrap();
        let e = g
            .run(&TrickplayCandidate {
                id: JfId::new_random(),
                path: bad.to_string_lossy().into_owned(),
                ..c.clone()
            })
            .await
            .unwrap_err();
        assert!(quiet_failure(&e), "{e}");

        let e = g
            .run(&TrickplayCandidate {
                id: JfId::new_random(),
                path: "/m/Film (2017) BR-DISK.iso".into(),
                ..c.clone()
            })
            .await
            .unwrap_err();
        assert!(quiet_failure(&e), "{e}");
        assert!(!quiet_failure("ffmpeg made no thumbnails"));
    }
}
