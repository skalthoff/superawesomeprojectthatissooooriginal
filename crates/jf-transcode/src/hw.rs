//! Finding out what the GPU can do, by asking ffmpeg to do it.
//!
//! Driver and firmware versions decide what works on an Intel Arc, so
//! rather than trusting a table, startup runs a one-second trial of each
//! piece (encoders, tone mappers) on a synthetic picture and keeps what
//! succeeds. `selftest` goes further and runs the real segment pipeline
//! on a generated clip to check keyframes land on the segment grid.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jf_core::config::{HwAccel, TonemapMethod, Transcoding};
use tokio::process::Command;

use crate::command::{Accel, CpuTonemap, GpuTonemap, QsvMap, Toolbox, VaapiSdr};
use crate::decision::EncoderSupport;

/// What this machine can do.
#[derive(Debug, Clone)]
pub struct Hardware {
    /// The GPU API to use, if any works.
    pub accel: Option<Accel>,
    /// What the GPU encodes (H.264 is always available, on the CPU at
    /// least).
    pub encoders: EncoderSupport,
    pub toolbox: Toolbox,
    /// What was tried and how it went, for the log and the self-test.
    pub notes: Vec<String>,
}

impl Hardware {
    /// CPU only.
    #[must_use]
    pub fn cpu_only(cpu_tonemap: CpuTonemap) -> Self {
        Self {
            accel: None,
            encoders: EncoderSupport::CPU,
            toolbox: Toolbox {
                render_node: PathBuf::new(),
                gpu_tonemap: None,
                cpu_tonemap,
                qsv_map: None,
                vaapi_sdr: VaapiSdr::default(),
            },
            notes: Vec::new(),
        }
    }
}

async fn list(ffmpeg: &Path, what: &str) -> BTreeSet<String> {
    let Ok(out) = Command::new(ffmpeg)
        .args(["-hide_banner", what])
        .kill_on_drop(true)
        .output()
        .await
    else {
        return BTreeSet::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let first = parts.next()?;
            // `-encoders`/`-filters` lines start with flags, then the name.
            if what == "-hwaccels" {
                return Some(first.to_owned());
            }
            parts.next().map(str::to_owned)
        })
        .collect()
}

/// Run ffmpeg with `args`; `Err` holds the end of its error output.
pub(crate) async fn trial(ffmpeg: &Path, args: &[String]) -> Result<(), String> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y"])
        .args(args)
        .kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(30), cmd.output()).await {
        Err(_) => Err("timed out".into()),
        Ok(Err(e)) => Err(e.to_string()),
        Ok(Ok(out)) if out.status.success() => Ok(()),
        Ok(Ok(out)) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let tail: Vec<&str> = err.lines().rev().take(3).collect();
            Err(tail.into_iter().rev().collect::<Vec<_>>().join(" / "))
        }
    }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_owned()).collect()
}

const TEST_INPUT: &[&str] = &[
    "-f",
    "lavfi",
    "-i",
    "testsrc2=size=1280x720:rate=24000/1001",
    "-t",
    "1",
];
const HDR_PARAMS: &str = "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc";

fn qsv_devices(render: &str) -> Vec<String> {
    s(&[
        "-init_hw_device",
        &format!("vaapi=va:{render},driver=iHD"),
        "-init_hw_device",
        "qsv=qs@va",
        "-filter_hw_device",
        "qs",
    ])
}

fn vaapi_devices(render: &str) -> Vec<String> {
    s(&[
        "-init_hw_device",
        &format!("vaapi=va:{render},driver=iHD"),
        "-filter_hw_device",
        "va",
    ])
}

async fn try_encoder(
    ffmpeg: &Path,
    render: &str,
    accel: Accel,
    encoder: &str,
    ten_bit: bool,
) -> Result<(), String> {
    let mut a = match accel {
        Accel::Qsv => qsv_devices(render),
        Accel::Vaapi => vaapi_devices(render),
    };
    a.extend(s(TEST_INPUT));
    let fmt = if ten_bit { "p010le" } else { "nv12" };
    let up = match accel {
        Accel::Qsv => format!("format={fmt},hwupload=extra_hw_frames=64,format=qsv"),
        Accel::Vaapi => format!("format={fmt},hwupload"),
    };
    a.extend(s(&["-vf", &up, "-c:v", encoder]));
    if ten_bit && encoder.starts_with("hevc") {
        a.extend(s(&["-profile:v", "main10"]));
    }
    a.extend(s(&["-f", "null", "-"]));
    trial(ffmpeg, &a).await
}

async fn try_tonemap(ffmpeg: &Path, render: &str, method: GpuTonemap) -> Result<(), String> {
    let mut a = s(&["-init_hw_device", &format!("vaapi=va:{render},driver=iHD")]);
    let vf = match method {
        GpuTonemap::Opencl => {
            a.extend(s(&[
                "-init_hw_device",
                "opencl=ocl@va",
                "-filter_hw_device",
                "ocl",
            ]));
            format!(
                "format=p010le,{HDR_PARAMS},hwupload,tonemap_opencl=format=nv12:p=bt709:t=bt709:m=bt709:tonemap=bt2390:peak=100:desat=0,hwdownload,format=nv12"
            )
        }
        GpuTonemap::Vpp => {
            a.extend(s(&["-filter_hw_device", "va"]));
            format!(
                "format=p010le,{HDR_PARAMS},hwupload,tonemap_vaapi=format=nv12:p=bt709:t=bt709:m=bt709,hwdownload,format=nv12"
            )
        }
    };
    a.extend(s(TEST_INPUT));
    a.extend(s(&["-vf", &vf, "-f", "null", "-"]));
    trial(ffmpeg, &a).await
}

/// A short H.264 file to decode on the GPU, since how decoded frames
/// reach the encoder is what the full-GPU chain depends on.
async fn trial_clip(ffmpeg: &Path) -> Option<PathBuf> {
    let path = std::env::temp_dir().join(format!("jf-hw-trial-{}.mkv", std::process::id()));
    // 1080 lines: not a multiple of 16, which is what tells the ways
    // of handing frames to QSV apart (a 720-line trial passes with a map
    // that fails on real 1080p video).
    let mut a = s(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=1920x1080:rate=24000/1001",
        "-t",
        "1",
    ]);
    a.extend(s(&[
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
    ]));
    a.push(path.to_string_lossy().into_owned());
    trial(ffmpeg, &a).await.ok().map(|()| path)
}

/// Run the real segment command, full GPU at 1080p, on `clip`: the
/// same arguments a transcode would use, so a pass here is a pass there.
async fn try_transcode(
    ffmpeg: &Path,
    clip: &Path,
    tb: &Toolbox,
    accel: Accel,
    codec: crate::types::VideoCodec,
) -> Result<(), String> {
    use crate::command::{EncodeSpec, Tier, VideoIn, VideoOut};
    use crate::ladder::Level;
    use crate::segments::Layout;
    use crate::types::{HdrHandling, SegmentContainer, VideoCodec};
    let spec = EncodeSpec {
        input: clip.to_owned(),
        video_in: VideoIn {
            index: 0,
            codec: "h264".into(),
            pix_fmt: Some("yuv420p".into()),
            width: 1920,
            height: 1080,
            interlaced: false,
            range_type: None,
            color_transfer: None,
        },
        audio_index: None,
        layout: Layout::new(1.0, Some(23.976), 3.0),
        container: if codec == VideoCodec::H264 {
            SegmentContainer::Ts
        } else {
            SegmentContainer::Mp4
        },
        video_out: VideoOut::Encode {
            codec,
            hdr: HdrHandling::Sdr,
            level: Level {
                width: 1920,
                height: 1080,
                video_bitrate: 8_000_000,
            },
        },
        audio_out: None,
        burn_in: None,
    };
    let dir = std::env::temp_dir().join(format!(
        "jf-hw-trial-{}-{accel:?}-{:?}-{}",
        std::process::id(),
        tb.qsv_map,
        codec.name()
    ));
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| e.to_string())?;
    let args: Vec<String> = crate::command::build(&spec, Tier::Gpu(accel), tb, 0, &dir)
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let r = trial(ffmpeg, &args).await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    r
}

/// Probe the machine. Takes a few seconds with a GPU, less without.
pub async fn detect(ffmpeg: &Path, cfg: &Transcoding) -> Hardware {
    let filters = list(ffmpeg, "-filters").await;
    let encoders = list(ffmpeg, "-encoders").await;
    let cpu_tonemap = if filters.contains("tonemapx") {
        CpuTonemap::Tonemapx
    } else if filters.contains("zscale") && filters.contains("tonemap") {
        CpuTonemap::Zscale
    } else {
        CpuTonemap::None
    };
    let mut hw = Hardware::cpu_only(cpu_tonemap);
    hw.notes.push(format!("cpu tone mapping: {cpu_tonemap:?}"));
    if cfg.hw_accel == HwAccel::None {
        hw.notes
            .push("hardware acceleration is off in the config".into());
        return hw;
    }
    if !cfg.render_node.exists() {
        hw.notes
            .push(format!("{} not found: CPU only", cfg.render_node.display()));
        return hw;
    }
    let render = cfg.render_node.to_string_lossy().into_owned();
    let order: &[Accel] = match cfg.hw_accel {
        HwAccel::Qsv => &[Accel::Qsv],
        HwAccel::Vaapi => &[Accel::Vaapi],
        _ => &[Accel::Qsv, Accel::Vaapi],
    };
    for &accel in order {
        let suffix = match accel {
            Accel::Qsv => "qsv",
            Accel::Vaapi => "vaapi",
        };
        let h264 = format!("h264_{suffix}");
        if !encoders.contains(&h264) {
            hw.notes.push(format!("{h264}: not in this ffmpeg"));
            continue;
        }
        match try_encoder(ffmpeg, &render, accel, &h264, false).await {
            Ok(()) => hw.notes.push(format!("{h264}: ok")),
            Err(e) => {
                hw.notes.push(format!("{h264}: failed: {e}"));
                continue;
            }
        }
        hw.accel = Some(accel);
        let hevc = format!("hevc_{suffix}");
        let av1 = format!("av1_{suffix}");
        let mut sup = EncoderSupport::CPU;
        for (name, ten, slot) in [(&hevc, false, 0), (&hevc, true, 2), (&av1, false, 1)] {
            if !encoders.contains(name.as_str()) {
                continue;
            }
            let r = try_encoder(ffmpeg, &render, accel, name, ten).await;
            let ok = r.is_ok();
            hw.notes.push(format!(
                "{name}{}: {}",
                if ten { " 10-bit" } else { "" },
                r.err().map_or("ok".into(), |e| format!("failed: {e}"))
            ));
            match slot {
                0 => sup.hevc = ok,
                1 => sup.av1 = ok,
                _ => sup.ten_bit = ok,
            }
        }
        hw.encoders = sup;
        break;
    }
    if hw.accel.is_none() {
        hw.notes.push("no GPU encoder works: CPU only".into());
        return hw;
    }
    hw.toolbox.render_node = cfg.render_node.clone();
    if hw.accel == Some(Accel::Qsv) {
        match trial_clip(ffmpeg).await {
            Some(clip) => {
                for m in [QsvMap::Derive, QsvMap::Reverse] {
                    let mut tb = hw.toolbox.clone();
                    tb.qsv_map = Some(m);
                    match try_transcode(
                        ffmpeg,
                        &clip,
                        &tb,
                        Accel::Qsv,
                        crate::types::VideoCodec::H264,
                    )
                    .await
                    {
                        Ok(()) => {
                            hw.notes.push(format!(
                                "full GPU (VA-API decode, QSV encode, {m:?} map): ok"
                            ));
                            hw.toolbox.qsv_map = Some(m);
                            break;
                        }
                        Err(e) => hw.notes.push(format!(
                            "full GPU (VA-API decode, QSV encode, {m:?} map): failed: {e}"
                        )),
                    }
                }
                if hw.toolbox.qsv_map.is_none() {
                    // Next best for SDR: keep the whole chain in VA-API.
                    use crate::types::VideoCodec;
                    let mut sup = VaapiSdr::default();
                    for codec in [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1] {
                        let name = format!("{}_vaapi", codec.name());
                        if !encoders.contains(&name) {
                            continue;
                        }
                        // Arc encodes in low-power mode (VDENC) only; other
                        // GPUs may have only the full-power mode. Once one
                        // codec works, the others must use the same mode.
                        let modes: &[bool] = match (sup.any(), sup.low_power) {
                            (false, _) => &[true, false],
                            (true, true) => &[true],
                            (true, false) => &[false],
                        };
                        let mut r = Err(String::new());
                        let mut errors = Vec::new();
                        for &lp in modes {
                            let mut tb = hw.toolbox.clone();
                            tb.vaapi_sdr.low_power = lp;
                            r = try_transcode(ffmpeg, &clip, &tb, Accel::Vaapi, codec).await;
                            match &r {
                                Ok(()) => {
                                    sup.low_power = lp;
                                    break;
                                }
                                Err(e) => errors.push(format!(
                                    "{}: {e}",
                                    if lp { "low power" } else { "full power" }
                                )),
                            }
                        }
                        let ok = r.is_ok();
                        let mode = if sup.low_power {
                            "low power"
                        } else {
                            "full power"
                        };
                        hw.notes.push(if ok {
                            format!("full GPU (VA-API decode, {name}, {mode}): ok")
                        } else {
                            format!(
                                "full GPU (VA-API decode, {name}): failed: {}",
                                errors.join(" | ")
                            )
                        });
                        match codec {
                            VideoCodec::H264 => sup.h264 = ok,
                            VideoCodec::Hevc => sup.hevc = ok,
                            VideoCodec::Av1 => sup.av1 = ok,
                        }
                    }
                    hw.toolbox.vaapi_sdr = sup;
                    hw.notes.push(if sup.any() {
                        "SDR video stays on the GPU through VA-API where it can; the rest is decoded on the CPU".into()
                    } else {
                        "SDR video is decoded on the CPU and encoded on the GPU".into()
                    });
                }
                let _ = tokio::fs::remove_file(&clip).await;
            }
            None => {
                hw.notes
                    .push("no trial clip (libx264 missing?): assuming the usual QSV chain".into());
                hw.toolbox.qsv_map = Some(QsvMap::Derive);
            }
        }
    }
    let order: &[GpuTonemap] = match cfg.tonemap {
        TonemapMethod::Off => &[],
        TonemapMethod::Opencl => &[GpuTonemap::Opencl],
        TonemapMethod::Vpp => &[GpuTonemap::Vpp],
        TonemapMethod::Auto => &[GpuTonemap::Opencl, GpuTonemap::Vpp],
    };
    for &m in order {
        let name = match m {
            GpuTonemap::Opencl => "tonemap_opencl",
            GpuTonemap::Vpp => "tonemap_vaapi",
        };
        if !filters.contains(name) {
            hw.notes.push(format!("{name}: not in this ffmpeg"));
            continue;
        }
        match try_tonemap(ffmpeg, &render, m).await {
            Ok(()) => {
                hw.notes.push(format!("{name}: ok"));
                hw.toolbox.gpu_tonemap = Some(m);
                break;
            }
            Err(e) => hw.notes.push(format!("{name}: failed: {e}")),
        }
    }
    hw
}
