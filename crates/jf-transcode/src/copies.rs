//! Download copies: a film or episode encoded once, start to end, into one
//! small file for a phone, on the GPU (AV1 on kenmore's Arc).
//!
//! Phone apps download through the plain file endpoints
//! (`/Items/{id}/Download`, `/Videos/{id}/stream?static=true`), which
//! carry no codec profile, so what the phone plays is known from what it
//! told us earlier (its `PlaybackInfo` profile) or from the kind of app.
//! A copy is only made when it is clearly smaller than the original.

use std::path::PathBuf;

use jf_core::media::{MediaInfo, MediaStream};

use crate::command::{BurnIn, EncodeSpec, FileContainer, VideoIn, VideoOut};
use crate::decision::{AudioTarget, EncoderSupport, chosen_audio, main_video};
use crate::ladder::Level;
use crate::segments::Layout;
use crate::types::{AudioCodec, HdrHandling, SegmentContainer, VideoCodec, is_hdr};

/// Keyframe spacing in copies, seconds: where a player can seek to.
const KEYFRAME_SECONDS: f64 = 4.0;

/// What a phone plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Device {
    pub av1: bool,
    pub hevc: bool,
    /// iPhone or iPad: MP4 with AAC only (no Matroska, no Opus).
    pub apple: bool,
}

/// How big copies are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Tallest picture, e.g. 720.
    pub max_height: i32,
    /// AV1 video bitrate at `max_height` and up to 30 fps, bits/s.
    /// HEVC and H.264 copies get more (see [`VideoCodec::efficiency`]).
    pub av1_bitrate: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_height: 720,
            av1_bitrate: 1_000_000,
        }
    }
}

/// The copy to make of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Target {
    pub codec: VideoCodec,
    pub level: Level,
    pub audio: AudioCodec,
    pub audio_bitrate: i64,
    pub container: FileContainer,
    /// Tone map HDR to SDR.
    pub tonemap: bool,
}

impl Target {
    /// Stable name used in cache file names, e.g. `av1-720p-1000k-opus96k`.
    #[must_use]
    pub fn name(&self) -> String {
        format!(
            "{}-{}-{}{}k",
            self.codec.name(),
            self.level.name(),
            self.audio.name(),
            self.audio_bitrate / 1000
        )
    }

    /// Video plus audio, bits/s.
    #[must_use]
    pub fn total_bitrate(&self) -> i64 {
        self.level.video_bitrate + self.audio_bitrate
    }

    /// Roughly how big the copy will be.
    #[must_use]
    pub fn estimated_size(&self, duration_seconds: f64) -> u64 {
        (self.total_bitrate() as f64 / 8.0 * duration_seconds.max(0.0)) as u64
    }
}

/// The codec for a phone: AV1 when both ends do it, then HEVC, else H.264.
#[must_use]
pub fn codec_for(dev: Device, enc: EncoderSupport) -> VideoCodec {
    if dev.av1 && enc.av1 {
        VideoCodec::Av1
    } else if dev.hevc && enc.hevc {
        VideoCodec::Hevc
    } else {
        VideoCodec::H264
    }
}

/// Decide the copy of a file, or `None` when the original is already about
/// as small (or there is no video to shrink).
#[must_use]
pub fn plan(
    info: &MediaInfo,
    source_ext: Option<&str>,
    dev: Device,
    enc: EncoderSupport,
    s: Settings,
) -> Option<Target> {
    let t = target(info, source_ext, dev, enc, s)?;
    // Not worth it unless the copy is well under the original.
    // Unknown: leave it, rather than encode a file that may be small.
    let v = main_video(info)?;
    let source = info.bitrate.or(v.bit_rate)?;
    if source.saturating_mul(10) <= t.total_bitrate().saturating_mul(15) {
        return None;
    }
    Some(t)
}

/// The copy of a file for `dev`, small or not: for a phone that can't
/// play the original at all. `None` when there is no video.
#[must_use]
pub fn target(
    info: &MediaInfo,
    source_ext: Option<&str>,
    dev: Device,
    enc: EncoderSupport,
    s: Settings,
) -> Option<Target> {
    let v = main_video(info)?;
    let (sw, sh) = (v.width?, v.height?);
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let codec = codec_for(dev, enc);
    let height = sh.min(s.max_height.max(144)) & !1;
    let width = ((f64::from(sw) * f64::from(height) / f64::from(sh)).round() as i32) & !1;
    let fps = v.real_frame_rate.or(v.average_frame_rate).unwrap_or(24.0);
    let video_bitrate = video_bitrate(codec, height, fps, s);
    let (audio, audio_bitrate) = if dev.apple {
        (AudioCodec::Aac, 128_000)
    } else {
        (AudioCodec::Opus, 96_000)
    };
    let mkv = !dev.apple
        && source_ext
            .is_some_and(|e| e.eq_ignore_ascii_case("mkv") || e.eq_ignore_ascii_case("webm"));
    let t = Target {
        codec,
        level: Level {
            width,
            height,
            video_bitrate,
        },
        audio,
        audio_bitrate,
        container: if mkv {
            FileContainer::Mkv
        } else if dev.apple {
            // The iPhone app downloads while the copy is made.
            FileContainer::Fmp4
        } else {
            FileContainer::Mp4
        },
        tonemap: is_hdr(v.video_range_type.as_deref()),
    };
    Some(t)
}

/// Video bitrate for `codec` at `height`: the AV1 setting scaled by
/// picture area (to the power 0.75: small pictures need relatively more
/// bits), frame rate and codec efficiency.
fn video_bitrate(codec: VideoCodec, height: i32, fps: f64, s: Settings) -> i64 {
    let area = (f64::from(height) / f64::from(s.max_height.max(144))).powi(2);
    let fps_factor = if fps > 40.0 { 1.4 } else { 1.0 };
    let eff = codec.efficiency() / VideoCodec::Av1.efficiency();
    let b = s.av1_bitrate as f64 * area.powf(0.75) * fps_factor * eff;
    // Whole kbps, so names stay stable.
    ((b / 1000.0).round() as i64).max(150) * 1000
}

/// Subtitle streams a Matroska copy carries along: text and bitmap ones
/// that Matroska holds, from inside the file.
#[must_use]
pub fn subtitle_indexes(info: &MediaInfo) -> Vec<i32> {
    info.streams
        .iter()
        .filter(|s| s.kind == "Subtitle" && !s.is_external)
        .filter(|s| {
            matches!(
                s.codec.as_deref().map(str::to_ascii_lowercase).as_deref(),
                Some(
                    "subrip"
                        | "srt"
                        | "ass"
                        | "ssa"
                        | "webvtt"
                        | "pgssub"
                        | "hdmv_pgs_subtitle"
                        | "dvdsub"
                        | "dvd_subtitle"
                )
            )
        })
        .map(|s| s.index)
        .collect()
}

/// The tracks a copy is made with, when the phone picked them: an audio
/// stream, and a subtitle burned into the picture (ffprobe indexes).
#[derive(Debug, Clone, Default)]
pub struct Picks {
    pub audio: Option<i32>,
    pub burn_in: Option<(i32, BurnIn)>,
}

impl Picks {
    /// The tracks `audio` and `subtitle` of `info` (whose streams include
    /// sidecar subtitle files). A subtitle that can't be burned in is
    /// left out.
    #[must_use]
    pub fn new(info: &MediaInfo, audio: Option<i32>, subtitle: Option<i32>) -> Self {
        let audio = audio.filter(|i| {
            info.streams
                .iter()
                .any(|s| s.kind == "Audio" && s.index == *i)
        });
        let burn_in = subtitle
            .filter(|i| *i >= 0)
            .and_then(|i| burn_in_for(info, i).map(|b| (i, b)));
        Self { audio, burn_in }
    }

    /// Part of the copy's cache name; empty for the file's defaults.
    #[must_use]
    pub fn key(&self) -> String {
        match (self.audio, &self.burn_in) {
            (None, None) => String::new(),
            (a, s) => format!(
                "a{}-s{}",
                a.map_or("d".to_owned(), |a| a.to_string()),
                s.as_ref().map_or("n".to_owned(), |(i, _)| i.to_string())
            ),
        }
    }
}

/// How to burn subtitle stream `index` of `info` into the picture.
fn burn_in_for(info: &MediaInfo, index: i32) -> Option<BurnIn> {
    let s = info
        .streams
        .iter()
        .find(|s| s.kind == "Subtitle" && s.index == index)?;
    if s.is_external {
        return s
            .is_text_subtitle_stream
            .then(|| s.path.clone())
            .flatten()
            .map(|p| BurnIn::ExternalText {
                path: PathBuf::from(p),
                fonts_dir: None,
            });
    }
    if s.is_text_subtitle_stream {
        let ordinal = info
            .streams
            .iter()
            .filter(|x| x.kind == "Subtitle" && !x.is_external && x.index < index)
            .count();
        Some(BurnIn::EmbeddedText {
            subtitle_ordinal: ordinal,
            fonts_dir: None,
        })
    } else {
        Some(BurnIn::Bitmap { index })
    }
}

/// What the encoder needs for the copy `t` of `input`, with the file's
/// default tracks.
#[must_use]
pub fn encode_spec(input: PathBuf, info: &MediaInfo, t: &Target) -> EncodeSpec {
    encode_spec_with(input, info, t, &Picks::default())
}

/// What the encoder needs for the copy `t` of `input`, with `picks`.
#[must_use]
pub fn encode_spec_with(input: PathBuf, info: &MediaInfo, t: &Target, picks: &Picks) -> EncodeSpec {
    let v: Option<&MediaStream> = main_video(info);
    let video_in = VideoIn {
        index: v.map_or(0, |v| v.index),
        codec: v.and_then(|v| v.codec.clone()).unwrap_or_default(),
        pix_fmt: v.and_then(|v| v.pixel_format.clone()),
        width: v.and_then(|v| v.width).unwrap_or(t.level.width),
        height: v.and_then(|v| v.height).unwrap_or(t.level.height),
        interlaced: v.is_some_and(|v| v.is_interlaced),
        range_type: v.and_then(|v| v.video_range_type.clone()),
        color_transfer: v.and_then(|v| v.color_transfer.clone()),
    };
    let duration = info.run_time_ticks.map_or(0.0, |t| t as f64 / 10_000_000.0);
    let fps = v.and_then(|v| v.real_frame_rate.or(v.average_frame_rate));
    let audio = chosen_audio(info, picks.audio);
    EncodeSpec {
        input,
        video_in,
        audio_index: audio.map(|a| a.index),
        layout: Layout::new(duration.max(KEYFRAME_SECONDS), fps, KEYFRAME_SECONDS),
        // Only decides the HEVC sample entry: `hvc1` in MP4 for Apple.
        container: match t.container {
            FileContainer::Mp4 | FileContainer::Fmp4 => SegmentContainer::Mp4,
            FileContainer::Mkv => SegmentContainer::Ts,
        },
        video_out: VideoOut::Encode {
            codec: t.codec,
            hdr: if t.tonemap {
                HdrHandling::Tonemap
            } else {
                HdrHandling::Sdr
            },
            level: t.level,
        },
        audio_out: audio.map(|_| AudioTarget::Encode {
            codec: t.audio,
            channels: 2,
            bitrate: Some(t.audio_bitrate),
        }),
        burn_in: picks.burn_in.as_ref().map(|(_, b)| b.clone()),
        audio_sample_rate: None,
    }
}

/// Where the copy `out` is written until it is complete.
#[must_use]
pub fn part_path(out: &std::path::Path) -> PathBuf {
    let mut p = out.as_os_str().to_owned();
    p.push(".part");
    PathBuf::from(p)
}

impl crate::Transcoder {
    /// Encode the copy `t` of `spec`'s input into `out`. Takes one GPU
    /// slot (shared with streaming), runs at low CPU priority, and falls
    /// back from the GPU to the CPU if an encoder fails. `progress` gets
    /// the seconds of the source done so far. `out` only appears once
    /// the copy is complete.
    ///
    /// # Errors
    /// If every tier fails.
    pub async fn encode_file(
        &self,
        spec: &EncodeSpec,
        container: FileContainer,
        subtitles: &[i32],
        out: &std::path::Path,
        progress: &(dyn Fn(f64) + Send + Sync),
    ) -> Result<(), crate::TranscodeError> {
        use crate::command::{Accel, Tier};
        let part = part_path(out);
        if let Some(dir) = out.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let gpu = self.hardware().accel.is_some();
        let mut tier = self.tier_for(spec);
        if gpu && !tier.uses_gpu() {
            // A download is never worth a CPU encode on a machine with a
            // GPU: that is what live playback falls back to.
            return Err(crate::TranscodeError::Failed(
                "the GPU can't encode this copy".into(),
            ));
        }
        loop {
            let started = std::time::Instant::now();
            let result = {
                // Leave room on the GPU for people watching: wait while
                // fewer than two slots are free.
                while tier.uses_gpu() && self.gpu_free() < 2 {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
                let _slot = self.slot(tier).await;
                tracing::info!(
                    input = %spec.input.display(),
                    tier = tier.name(),
                    out = %out.display(),
                    "encoding download copy"
                );
                let args = crate::command::build_file(
                    spec,
                    tier,
                    &self.hardware().toolbox,
                    container,
                    subtitles,
                    &part,
                );
                run(self.ffmpeg(), &args, progress).await
            };
            match result {
                Ok(()) => {
                    tokio::fs::rename(&part, out).await?;
                    tracing::info!(
                        out = %out.display(),
                        tier = tier.name(),
                        seconds = started.elapsed().as_secs(),
                        "download copy ready"
                    );
                    return Ok(());
                }
                Err(e) => {
                    let _ = tokio::fs::remove_file(&part).await;
                    let next = match tier {
                        Tier::Gpu(a) => Some(Tier::CpuDecode(a)),
                        Tier::CpuDecode(Accel::Qsv | Accel::Vaapi) if !gpu => Some(Tier::Cpu),
                        Tier::CpuDecode(_) => None,
                        Tier::Cpu => None,
                    };
                    tracing::warn!(
                        input = %spec.input.display(),
                        tier = tier.name(),
                        error = %e,
                        "download copy encode failed"
                    );
                    match next {
                        Some(t) => tier = t,
                        None => return Err(e),
                    }
                }
            }
        }
    }
}

/// Run ffmpeg (under `nice` where there is one) and report progress from
/// its `-progress pipe:1` output.
async fn run(
    ffmpeg: &std::path::Path,
    args: &[std::ffi::OsString],
    progress: &(dyn Fn(f64) + Send + Sync),
) -> Result<(), crate::TranscodeError> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    use tokio::process::Command;

    let spawn = |nice: bool| {
        let mut cmd = if nice {
            let mut c = Command::new("nice");
            c.args(["-n", "10"]).arg(ffmpeg);
            c
        } else {
            Command::new(ffmpeg)
        };
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
    };
    let mut child = match spawn(true) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            spawn(false).map_err(crate::TranscodeError::Spawn)?
        }
        Err(e) => return Err(crate::TranscodeError::Spawn(e)),
    };
    let mut stderr = child.stderr.take();
    let err_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(e) = stderr.as_mut() {
            let _ = e.read_to_end(&mut buf).await;
        }
        buf
    });
    if let Some(out) = child.stdout.take() {
        let mut lines = BufReader::new(out).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(us) = line
                .strip_prefix("out_time_us=")
                .and_then(|v| v.trim().parse::<i64>().ok())
            {
                progress(us as f64 / 1_000_000.0);
            }
        }
    }
    let status = child.wait().await?;
    let err = err_task.await.unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        let text = String::from_utf8_lossy(&err);
        let tail: Vec<&str> = text.lines().rev().take(6).collect();
        Err(crate::TranscodeError::Failed(format!(
            "{status}: {}",
            tail.into_iter().rev().collect::<Vec<_>>().join(" | ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(w: i32, h: i32, bitrate: i64, hdr: bool) -> MediaInfo {
        MediaInfo {
            container: Some("mkv".into()),
            bitrate: Some(bitrate),
            run_time_ticks: Some(7200 * 10_000_000),
            streams: vec![
                MediaStream {
                    kind: "Video".into(),
                    index: 0,
                    codec: Some("hevc".into()),
                    width: Some(w),
                    height: Some(h),
                    real_frame_rate: Some(23.976),
                    video_range_type: Some(if hdr { "HDR10" } else { "SDR" }.into()),
                    ..MediaStream::default()
                },
                MediaStream {
                    kind: "Audio".into(),
                    index: 1,
                    codec: Some("eac3".into()),
                    is_default: true,
                    ..MediaStream::default()
                },
                MediaStream {
                    kind: "Subtitle".into(),
                    index: 2,
                    codec: Some("subrip".into()),
                    ..MediaStream::default()
                },
                MediaStream {
                    kind: "Subtitle".into(),
                    index: 3,
                    codec: Some("mov_text".into()),
                    ..MediaStream::default()
                },
            ],
            ..MediaInfo::default()
        }
    }

    const ARC: EncoderSupport = EncoderSupport {
        hevc: true,
        av1: true,
        ten_bit: true,
        av1_ten_bit: true,
        prefer_av1: true,
    };
    const ANDROID: Device = Device {
        av1: true,
        hevc: true,
        apple: false,
    };

    #[test]
    fn android_gets_av1_720p_opus_in_mkv() {
        let t = plan(
            &info(3840, 2160, 40_000_000, true),
            Some("mkv"),
            ANDROID,
            ARC,
            Settings::default(),
        )
        .unwrap();
        assert_eq!(t.codec, VideoCodec::Av1);
        assert_eq!((t.level.width, t.level.height), (1280, 720));
        assert_eq!(t.level.video_bitrate, 1_000_000);
        assert_eq!(t.audio, AudioCodec::Opus);
        assert_eq!(t.container, FileContainer::Mkv);
        assert!(t.tonemap);
        assert_eq!(t.name(), "av1-720p-1000k-opus96k");
        // A two-hour film: under a gigabyte.
        assert!(t.estimated_size(7200.0) < 1_000_000_000);
    }

    #[test]
    fn older_iphone_gets_hevc_aac_mp4() {
        let dev = Device {
            av1: false,
            hevc: true,
            apple: true,
        };
        let t = plan(
            &info(1920, 1080, 10_000_000, false),
            Some("mkv"),
            dev,
            ARC,
            Settings::default(),
        )
        .unwrap();
        assert_eq!(t.codec, VideoCodec::Hevc);
        assert_eq!(t.audio, AudioCodec::Aac);
        assert_eq!(t.container, FileContainer::Fmp4);
        assert!(t.level.video_bitrate > 1_000_000);
    }

    #[test]
    fn small_originals_are_left_alone() {
        assert!(
            plan(
                &info(1280, 720, 1_400_000, false),
                Some("mp4"),
                ANDROID,
                ARC,
                Settings::default()
            )
            .is_none()
        );
    }

    #[test]
    fn low_resolution_sources_keep_their_size_with_fewer_bits() {
        let t = plan(
            &info(720, 480, 5_000_000, false),
            Some("mkv"),
            ANDROID,
            ARC,
            Settings::default(),
        )
        .unwrap();
        assert_eq!(t.level.height, 480);
        assert!(t.level.video_bitrate < 1_000_000 && t.level.video_bitrate > 400_000);
    }

    #[test]
    fn no_av1_encoder_means_hevc() {
        let enc = EncoderSupport { av1: false, ..ARC };
        assert_eq!(codec_for(ANDROID, enc), VideoCodec::Hevc);
        assert_eq!(codec_for(ANDROID, EncoderSupport::CPU), VideoCodec::H264);
    }

    #[test]
    fn mkv_copies_keep_matroska_subtitles() {
        assert_eq!(subtitle_indexes(&info(1920, 1080, 1, false)), vec![2]);
    }

    #[test]
    fn spec_downmixes_and_tonemaps() {
        let i = info(3840, 2160, 40_000_000, true);
        let t = plan(&i, Some("mkv"), ANDROID, ARC, Settings::default()).unwrap();
        let spec = encode_spec("/m/a.mkv".into(), &i, &t);
        assert_eq!(spec.audio_index, Some(1));
        assert!(matches!(
            spec.audio_out,
            Some(AudioTarget::Encode {
                codec: AudioCodec::Opus,
                channels: 2,
                ..
            })
        ));
        assert!(matches!(
            spec.video_out,
            VideoOut::Encode {
                hdr: HdrHandling::Tonemap,
                ..
            }
        ));
    }

    #[test]
    fn picked_tracks_are_used_and_named() {
        let mut i = info(1920, 1080, 10_000_000, false);
        i.streams.push(MediaStream {
            kind: "Audio".into(),
            index: 4,
            codec: Some("aac".into()),
            ..MediaStream::default()
        });
        i.streams[2].is_text_subtitle_stream = true;
        let t = plan(&i, Some("mkv"), ANDROID, ARC, Settings::default()).unwrap();
        assert_eq!(Picks::default().key(), "");
        // A track the file doesn't have is ignored.
        assert!(Picks::new(&i, Some(9), None).audio.is_none());
        let p = Picks::new(&i, Some(4), Some(2));
        assert_eq!(p.key(), "a4-s2");
        let spec = encode_spec_with("/m/a.mkv".into(), &i, &t, &p);
        assert_eq!(spec.audio_index, Some(4));
        assert!(matches!(
            spec.burn_in,
            Some(BurnIn::EmbeddedText {
                subtitle_ordinal: 0,
                ..
            })
        ));
        // A bitmap track is burned in by index; "off" burns nothing.
        i.streams[2].is_text_subtitle_stream = false;
        assert!(matches!(
            Picks::new(&i, None, Some(2)).burn_in,
            Some((2, BurnIn::Bitmap { index: 2 }))
        ));
        assert!(Picks::new(&i, None, Some(-1)).burn_in.is_none());
    }
}
