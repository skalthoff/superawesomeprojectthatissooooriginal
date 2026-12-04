//! `jellyfin-rs transcode-selftest`: run the real segment pipeline on a
//! generated clip with every tier this machine has, and check what
//! matters for seeking and quality switching:
//!
//! - an encode started mid-file cuts segments at the same times as one
//!   started at zero (so seek-started segments line up with cached ones);
//! - two quality levels cut at the same times (so players can switch);
//! - how long the first segment takes (start and seek latency).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::process::Command;

use crate::command::{self, EncodeSpec, Tier, VideoIn, VideoOut};
use crate::decision::AudioTarget;
use crate::hw::{Hardware, trial};
use crate::ladder::Level;
use crate::segments::Layout;
use crate::types::{AudioCodec, HdrHandling, SegmentContainer, VideoCodec};

/// The outcome of a self-test.
#[derive(Debug, Default)]
pub struct Report {
    pub lines: Vec<String>,
    pub failures: usize,
}

impl Report {
    fn ok(&mut self, s: String) {
        self.lines.push(format!("ok    {s}"));
    }
    fn fail(&mut self, s: String) {
        self.failures += 1;
        self.lines.push(format!("FAIL  {s}"));
    }
    fn note(&mut self, s: String) {
        self.lines.push(format!("      {s}"));
    }
}

const CLIP_SECONDS: f64 = 24.0;

async fn make_clip(ffmpeg: &Path, out: &Path, hdr: bool) -> Result<(), String> {
    let mut a: Vec<String> = [
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=24000/1001",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-t",
        &CLIP_SECONDS.to_string(),
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    if hdr {
        a.extend(
            [
                "-vf",
                "format=yuv420p10le",
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-x265-params",
                "log-level=error:keyint=240",
                "-color_primaries",
                "bt2020",
                "-color_trc",
                "smpte2084",
                "-colorspace",
                "bt2020nc",
            ]
            .iter()
            .map(|s| (*s).to_owned()),
        );
    } else {
        a.extend(
            [
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "240",
                "-pix_fmt",
                "yuv420p",
            ]
            .iter()
            .map(|s| (*s).to_owned()),
        );
    }
    a.extend(
        ["-c:a", "ac3", "-b:a", "384k"]
            .iter()
            .map(|s| (*s).to_owned()),
    );
    a.push(out.to_string_lossy().into_owned());
    trial(ffmpeg, &a).await
}

/// Video start time of a segment file, in seconds.
async fn start_time(ffprobe: &Path, file: &Path) -> Option<f64> {
    let out = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=start_time",
            "-of",
            "csv=p=0",
        ])
        .arg(file)
        .output()
        .await
        .ok()?;
    // Printed once per program and once per stream; any copy will do.
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.trim().parse().ok())
}

fn spec(
    input: &Path,
    hdr: bool,
    level: Level,
    codec: VideoCodec,
    container: SegmentContainer,
) -> EncodeSpec {
    EncodeSpec {
        input: input.to_owned(),
        video_in: VideoIn {
            index: 0,
            codec: if hdr { "hevc" } else { "h264" }.into(),
            pix_fmt: Some(if hdr { "yuv420p10le" } else { "yuv420p" }.into()),
            width: 1920,
            height: 1080,
            interlaced: false,
            range_type: hdr.then(|| "HDR10".into()),
            color_transfer: hdr.then(|| "smpte2084".into()),
        },
        audio_index: Some(1),
        layout: Layout::new(CLIP_SECONDS, Some(23.976), 3.0),
        container,
        video_out: VideoOut::Encode {
            codec,
            hdr: if hdr {
                HdrHandling::Tonemap
            } else {
                HdrHandling::Sdr
            },
            level,
        },
        audio_out: Some(AudioTarget::Encode {
            codec: AudioCodec::Aac,
            channels: 2,
            bitrate: Some(192_000),
        }),
        burn_in: None,
    }
}

/// Run one encode to the end; returns time to the first segment.
async fn encode(
    ffmpeg: &Path,
    spec: &EncodeSpec,
    tier: Tier,
    hw: &Hardware,
    start: u32,
    dir: &Path,
) -> Result<Duration, String> {
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| e.to_string())?;
    let args = command::build(spec, tier, &hw.toolbox, start, dir);
    let t = Instant::now();
    let mut child = Command::new(ffmpeg)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| e.to_string())?;
    let first = dir.join(format!("{start}.{}", spec.container.extension()));
    let mut first_at = None;
    loop {
        if first_at.is_none() && first.exists() {
            first_at = Some(t.elapsed());
        }
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if !status.success() {
                let out = child.wait_with_output().await.map_err(|e| e.to_string())?;
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(err.lines().rev().take(4).collect::<Vec<_>>().join(" / "));
            }
            break;
        }
        if t.elapsed() > Duration::from_secs(120) {
            return Err("timed out".into());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(first_at.unwrap_or_else(|| t.elapsed()))
}

/// Run the self-test in `work` (a scratch directory).
pub async fn run(ffmpeg: &Path, ffprobe: &Path, hw: &Hardware, work: &Path) -> Report {
    let mut r = Report::default();
    for n in &hw.notes {
        r.note(n.clone());
    }
    let mut tiers = Vec::new();
    if let Some(a) = hw.accel {
        tiers.push(Tier::Gpu(a));
        // The full VA-API chain SDR takes when the QSV hand-off fails.
        if a == command::Accel::Qsv && hw.toolbox.vaapi_sdr.any() {
            tiers.push(Tier::Gpu(command::Accel::Vaapi));
        }
        tiers.push(Tier::CpuDecode(a));
    }
    tiers.push(Tier::Cpu);

    let sdr = work.join("sdr.mkv");
    if let Err(e) = make_clip(ffmpeg, &sdr, false).await {
        r.fail(format!("making the SDR test clip: {e}"));
        return r;
    }
    let hdr = work.join("hdr.mkv");
    let have_hdr = match make_clip(ffmpeg, &hdr, true).await {
        Ok(()) => true,
        Err(e) => {
            r.note(format!("no HDR test clip (needs libx265): {e}"));
            false
        }
    };

    let hi = Level {
        width: 1920,
        height: 1080,
        video_bitrate: 8_000_000,
    };
    let lo = Level {
        width: 1280,
        height: 720,
        video_bitrate: 3_000_000,
    };
    for &tier in &tiers {
        let codecs: Vec<VideoCodec> = match tier {
            Tier::Gpu(command::Accel::Vaapi) if hw.accel == Some(command::Accel::Qsv) => {
                [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1]
                    .into_iter()
                    .filter(|c| hw.toolbox.vaapi_sdr.has(*c))
                    .collect()
            }
            // Every codec the GPU encodes, wherever the frames come from:
            // CPU decode is what most transcodes on kenmore use.
            Tier::Gpu(_) | Tier::CpuDecode(_) => {
                let mut v = vec![VideoCodec::H264];
                if hw.encoders.hevc {
                    v.push(VideoCodec::Hevc);
                }
                if hw.encoders.av1 {
                    v.push(VideoCodec::Av1);
                }
                v
            }
            _ => vec![VideoCodec::H264],
        };
        for codec in codecs {
            let container = if codec == VideoCodec::H264 {
                SegmentContainer::Ts
            } else {
                SegmentContainer::Mp4
            };
            for is_hdr in [false, true] {
                let vaapi_fallback = tier == Tier::Gpu(command::Accel::Vaapi)
                    && hw.accel == Some(command::Accel::Qsv);
                if is_hdr && (!have_hdr || codec != VideoCodec::H264 || vaapi_fallback) {
                    continue;
                }
                let input = if is_hdr { &hdr } else { &sdr };
                // Transcodes never take a full-GPU chain detection found
                // broken; report that instead of failing on it.
                let opencl_moves =
                    is_hdr && hw.toolbox.gpu_tonemap == Some(command::GpuTonemap::Opencl);
                if tier == Tier::Gpu(command::Accel::Qsv)
                    && hw.toolbox.qsv_map.is_none()
                    && !opencl_moves
                {
                    r.note(format!(
                        "skip  {} {}{}: no QSV hand-off here; see the vaapi or cpu-decode lines",
                        tier.name(),
                        codec.name(),
                        if is_hdr { " HDR10->SDR" } else { "" }
                    ));
                    continue;
                }
                let label = format!(
                    "{} {}{}",
                    tier.name(),
                    codec.name(),
                    if is_hdr { " HDR10->SDR" } else { "" }
                );
                check(
                    ffmpeg, ffprobe, hw, &mut r, &label, tier, input, is_hdr, codec, container, hi,
                    lo, work,
                )
                .await;
            }
        }
    }
    r
}

#[allow(clippy::too_many_arguments)]
async fn check(
    ffmpeg: &Path,
    ffprobe: &Path,
    hw: &Hardware,
    r: &mut Report,
    label: &str,
    tier: Tier,
    input: &Path,
    is_hdr: bool,
    codec: VideoCodec,
    container: SegmentContainer,
    hi: Level,
    lo: Level,
    work: &Path,
) {
    let base = work.join(label.replace([' ', '>', '+'], "_"));
    let s_hi = spec(input, is_hdr, hi, codec, container);
    let s_lo = spec(input, is_hdr, lo, codec, container);
    let from0 = base.join("hi0");
    let from4 = base.join("hi4");
    let low = base.join("lo4");
    let t0 = match encode(ffmpeg, &s_hi, tier, hw, 0, &from0).await {
        Ok(t) => t,
        Err(e) => {
            r.fail(format!("{label}: {e}"));
            return;
        }
    };
    let t4 = match encode(ffmpeg, &s_hi, tier, hw, 4, &from4).await {
        Ok(t) => t,
        Err(e) => {
            r.fail(format!("{label}: seek-start encode: {e}"));
            return;
        }
    };
    if let Err(e) = encode(ffmpeg, &s_lo, tier, hw, 4, &low).await {
        r.fail(format!("{label}: second level: {e}"));
        return;
    }
    let ext = container.extension();
    let count = s_hi.layout.count();
    let frame = 1001.0 / 24000.0;
    let mut worst: f64 = 0.0;
    let mut missing = Vec::new();
    for n in 4..count {
        let probe = |dir: PathBuf| {
            let seg = dir.join(format!("{n}.{ext}"));
            async move {
                if container == SegmentContainer::Mp4 {
                    // fMP4 segments need their header to be read.
                    let init = std::fs::read_dir(&dir)
                        .ok()?
                        .flatten()
                        .find(|e| e.file_name().to_string_lossy().starts_with("init-"))?;
                    let mut bytes = std::fs::read(init.path()).ok()?;
                    bytes.extend(std::fs::read(&seg).ok()?);
                    let joined = dir.join(format!("probe-{n}.mp4"));
                    std::fs::write(&joined, bytes).ok()?;
                    start_time(ffprobe, &joined).await
                } else {
                    start_time(ffprobe, &seg).await
                }
            }
        };
        let (a, b, c) = (
            probe(from0.clone()).await,
            probe(from4.clone()).await,
            probe(low.clone()).await,
        );
        match (a, b, c) {
            (Some(a), Some(b), Some(c)) => {
                worst = worst.max((a - b).abs()).max((b - c).abs());
            }
            _ => missing.push(n),
        }
    }
    if !missing.is_empty() {
        r.fail(format!(
            "{label}: segments missing or unreadable: {missing:?}"
        ));
    } else if worst > frame * 1.01 {
        r.fail(format!(
            "{label}: segments drift {:.0} ms between encodes (more than a frame)",
            worst * 1000.0
        ));
    } else {
        r.ok(format!(
            "{label}: aligned across seek and levels (worst {:.0} ms); first segment in {} ms, after seek {} ms",
            worst * 1000.0,
            t0.as_millis(),
            t4.as_millis()
        ));
    }
}
