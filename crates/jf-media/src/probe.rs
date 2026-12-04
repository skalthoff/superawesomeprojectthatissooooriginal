//! Reading streams, chapters and tags from media files with ffprobe.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jf_core::media::{Chapter, MediaInfo, MediaStream};
use serde::Deserialize;
use tokio::process::Command;
use tokio::sync::Semaphore;

/// Ticks (100 ns) per second, Jellyfin's time unit.
pub const TICKS_PER_SECOND: f64 = 10_000_000.0;

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("could not run ffprobe: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("ffprobe timed out")]
    Timeout,
    #[error("ffprobe failed: {0}")]
    Failed(String),
    #[error("ffprobe output was not understood: {0}")]
    Parse(#[from] serde_json::Error),
}

/// Runs ffprobe, a few at a time.
#[derive(Clone)]
pub struct Prober {
    ffprobe: PathBuf,
    permits: Arc<Semaphore>,
    timeout: Duration,
}

impl Prober {
    /// `ffprobe` is the binary to run; `concurrency` caps parallel probes.
    #[must_use]
    pub fn new(ffprobe: impl Into<PathBuf>, concurrency: usize) -> Self {
        Self {
            ffprobe: ffprobe.into(),
            permits: Arc::new(Semaphore::new(concurrency.max(1))),
            timeout: Duration::from_secs(120),
        }
    }

    /// Probe a file (or a DVD/Blu-ray folder's main title).
    ///
    /// # Errors
    /// If ffprobe can't run, fails, times out or prints something unexpected.
    pub async fn probe(&self, path: &Path) -> Result<MediaInfo, ProbeError> {
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| ProbeError::Timeout)?;
        let mut cmd = Command::new(&self.ffprobe);
        cmd.args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-show_chapters",
        ]);
        cmd.arg(probe_target(path));
        cmd.kill_on_drop(true);
        let out = tokio::time::timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| ProbeError::Timeout)??;
        if !out.status.success() {
            let msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(ProbeError::Failed(msg));
        }
        let raw: Raw = serde_json::from_slice(&out.stdout)?;
        Ok(normalize(raw, path))
    }
}

/// ffprobe reads Blu-ray folders through the `bluray:` protocol and DVDs
/// through their first title set.
fn probe_target(path: &Path) -> std::ffi::OsString {
    if path.is_dir() {
        if path.join("BDMV").is_dir() {
            let mut s = std::ffi::OsString::from("bluray:");
            s.push(path);
            return s;
        }
        let ifo = path.join("VIDEO_TS").join("VIDEO_TS.IFO");
        if ifo.exists() {
            return ifo.into_os_string();
        }
    }
    path.as_os_str().to_owned()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Raw {
    streams: Vec<RawStream>,
    format: RawFormat,
    chapters: Vec<RawChapter>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawFormat {
    format_name: Option<String>,
    duration: Option<String>,
    bit_rate: Option<String>,
    tags: BTreeMap<String, String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawChapter {
    start_time: Option<String>,
    tags: BTreeMap<String, String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawStream {
    index: i32,
    codec_name: Option<String>,
    codec_type: Option<String>,
    codec_tag_string: Option<String>,
    profile: Option<String>,
    level: Option<f64>,
    width: Option<i32>,
    height: Option<i32>,
    sample_aspect_ratio: Option<String>,
    display_aspect_ratio: Option<String>,
    pix_fmt: Option<String>,
    color_range: Option<String>,
    color_space: Option<String>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
    field_order: Option<String>,
    refs: Option<i32>,
    is_avc: Option<String>,
    r_frame_rate: Option<String>,
    avg_frame_rate: Option<String>,
    time_base: Option<String>,
    bit_rate: Option<String>,
    bits_per_raw_sample: Option<String>,
    bits_per_sample: Option<i32>,
    sample_rate: Option<String>,
    channels: Option<i32>,
    channel_layout: Option<String>,
    disposition: BTreeMap<String, i32>,
    tags: BTreeMap<String, String>,
    side_data_list: Vec<serde_json::Value>,
}

fn rate(s: Option<&str>) -> Option<f64> {
    let (n, d) = s?.split_once('/')?;
    let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
    (d > 0.0 && n > 0.0).then(|| (n / d * 1000.0).round() / 1000.0)
}

fn tag<'a>(tags: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    tags.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

fn bit_depth(pix_fmt: Option<&str>) -> Option<i32> {
    let p = pix_fmt?;
    if p.contains("p10") || p.contains("10le") || p.contains("10be") {
        Some(10)
    } else if p.contains("p12") || p.contains("12le") {
        Some(12)
    } else {
        Some(8)
    }
}

fn container(format_name: Option<&str>, path: &Path) -> Option<String> {
    let names: Vec<&str> = format_name?.split(',').collect();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if names.contains(&"matroska") {
        return Some(
            if ext.as_deref() == Some("webm") {
                "webm"
            } else {
                "mkv"
            }
            .to_owned(),
        );
    }
    if let Some(e) = ext.as_deref()
        && names.contains(&e)
    {
        return Some(e.to_owned());
    }
    match names[0] {
        "mpegts" => Some("ts".to_owned()),
        "mpeg" => Some("mpeg".to_owned()),
        first => Some(first.to_owned()),
    }
}

/// Upstream's `NormalizeSubtitleCodec`: the names clients put in their
/// subtitle profiles for bitmap formats.
fn subtitle_codec(codec: &str) -> String {
    match codec {
        "dvb_subtitle" => "DVBSUB",
        "dvb_teletext" => "DVBTXT",
        "dvd_subtitle" => "DVDSUB",
        "hdmv_pgs_subtitle" => "PGSSUB",
        other => other,
    }
    .to_owned()
}

fn normalize(raw: Raw, path: &Path) -> MediaInfo {
    let mut streams = Vec::with_capacity(raw.streams.len());
    for s in raw.streams {
        let disposition = |k: &str| s.disposition.get(k).copied().unwrap_or(0) == 1;
        let kind = match s.codec_type.as_deref() {
            Some("video") if disposition("attached_pic") => "EmbeddedImage",
            Some("video") => "Video",
            Some("audio") => "Audio",
            Some("subtitle") => "Subtitle",
            Some("attachment") => continue,
            _ => "Data",
        };
        let dovi = s.side_data_list.iter().find(|d| {
            d.get("side_data_type")
                .and_then(|t| t.as_str())
                .is_some_and(|t| t.contains("DOVI"))
        });
        let dv = |k: &str| {
            dovi.and_then(|d| d.get(k))
                .and_then(serde_json::Value::as_i64)
                .and_then(|v| i32::try_from(v).ok())
        };
        let language = tag(&s.tags, "language").map(str::to_owned);
        let mut m = MediaStream {
            kind: kind.to_owned(),
            index: s.index,
            codec: if kind == "Subtitle" {
                s.codec_name.as_deref().map(subtitle_codec)
            } else {
                s.codec_name.clone()
            },
            codec_tag: s
                .codec_tag_string
                .filter(|t| !t.starts_with('[') && !t.is_empty()),
            profile: s.profile.filter(|p| p != "unknown"),
            level: s.level.filter(|l| *l > 0.0),
            language,
            title: tag(&s.tags, "title").map(str::to_owned),
            time_base: s.time_base,
            bit_rate: s
                .bit_rate
                .as_deref()
                .and_then(|b| b.parse().ok())
                .or_else(|| {
                    tag(&s.tags, "BPS")
                        .or_else(|| tag(&s.tags, "BPS-eng"))
                        .and_then(|b| b.parse().ok())
                }),
            width: s.width,
            height: s.height,
            aspect_ratio: s.display_aspect_ratio.filter(|a| a != "0:1"),
            average_frame_rate: rate(s.avg_frame_rate.as_deref()),
            real_frame_rate: rate(s.r_frame_rate.as_deref()),
            ref_frames: s.refs,
            is_interlaced: s
                .field_order
                .as_deref()
                .is_some_and(|f| !f.is_empty() && f != "progressive" && f != "unknown"),
            is_avc: s.is_avc.as_deref().map(|v| v == "true"),
            is_anamorphic: s
                .sample_aspect_ratio
                .as_deref()
                .map(|r| r != "1:1" && r != "0:1"),
            color_range: s.color_range,
            color_space: s.color_space,
            color_transfer: s.color_transfer,
            color_primaries: s.color_primaries,
            dv_version_major: dv("dv_version_major"),
            dv_version_minor: dv("dv_version_minor"),
            dv_profile: dv("dv_profile"),
            dv_level: dv("dv_level"),
            rpu_present_flag: dv("rpu_present_flag"),
            el_present_flag: dv("el_present_flag"),
            bl_present_flag: dv("bl_present_flag"),
            dv_bl_signal_compatibility_id: dv("dv_bl_signal_compatibility_id"),
            channels: s.channels,
            channel_layout: s.channel_layout,
            sample_rate: s.sample_rate.as_deref().and_then(|r| r.parse().ok()),
            is_default: disposition("default"),
            is_forced: disposition("forced"),
            is_hearing_impaired: disposition("hearing_impaired"),
            is_original: disposition("original"),
            ..MediaStream::default()
        };
        if kind == "Video" {
            m.bit_depth = s
                .bits_per_raw_sample
                .as_deref()
                .and_then(|b| b.parse().ok())
                .or_else(|| bit_depth(s.pix_fmt.as_deref()));
            m.pixel_format = s.pix_fmt;
        } else if kind == "Audio" {
            m.bit_depth = s.bits_per_sample.filter(|b| *b > 0);
        }
        m.finish();
        streams.push(m);
    }

    let duration = raw
        .format
        .duration
        .as_deref()
        .and_then(|d| d.parse::<f64>().ok());
    #[allow(clippy::cast_possible_truncation)]
    let run_time_ticks = duration.map(|d| (d * TICKS_PER_SECOND) as i64);
    #[allow(clippy::cast_possible_truncation)]
    let chapters = raw
        .chapters
        .into_iter()
        .map(|c| Chapter {
            start_position_ticks: c
                .start_time
                .as_deref()
                .and_then(|t| t.parse::<f64>().ok())
                .map_or(0, |t| (t * TICKS_PER_SECOND) as i64),
            name: tag(&c.tags, "title").map(str::to_owned),
        })
        .collect();

    MediaInfo {
        container: container(raw.format.format_name.as_deref(), path),
        bitrate: raw.format.bit_rate.as_deref().and_then(|b| b.parse().ok()),
        run_time_ticks,
        streams,
        chapters,
        tags: raw
            .format
            .tags
            .into_iter()
            .map(|(k, v)| (k.to_lowercase(), v))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rates_and_containers() {
        assert_eq!(rate(Some("24000/1001")), Some(23.976));
        assert_eq!(rate(Some("0/0")), None);
        let p = Path::new("/m/a.mkv");
        assert_eq!(container(Some("matroska,webm"), p).as_deref(), Some("mkv"));
        let p = Path::new("/m/a.mp4");
        assert_eq!(
            container(Some("mov,mp4,m4a,3gp,3g2,mj2"), p).as_deref(),
            Some("mp4")
        );
        assert_eq!(
            container(Some("mpegts"), Path::new("/a.m2ts")).as_deref(),
            Some("ts")
        );
    }
}
