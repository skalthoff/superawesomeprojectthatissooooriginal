//! Music: `/Audio/{id}/universal`. The client lists what it plays
//! (`Container=mp3,m4a|aac,flac,...`); a track it can play is sent as is,
//! anything else is transcoded to the format it asked for and streamed
//! while it encodes.
//!
//! A finished transcode from the start of a track is kept in the cache,
//! so replays, seeks and skips back are served from disk with byte ranges.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use jf_core::media::MediaInfo;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use tokio::sync::{Semaphore, mpsc};

use crate::cache;
use crate::profile::{container_allows, list_allows, normalize_codec};

/// What a `universal` request says the client can take.
#[derive(Debug, Clone, Default)]
pub struct UniversalAsk {
    /// `Container`: `mp3`, `m4a|aac`, `webm|opus`, ...
    pub containers: Vec<String>,
    /// `AudioCodec`: what to transcode to.
    pub audio_codec: Option<String>,
    /// `TranscodingContainer`.
    pub transcoding_container: Option<String>,
    pub max_streaming_bitrate: Option<i64>,
    pub audio_bitrate: Option<i64>,
    pub max_channels: Option<i32>,
    pub transcoding_channels: Option<i32>,
    pub max_sample_rate: Option<i32>,
    pub max_bit_depth: Option<i32>,
}

/// The track's audio stream: the first one.
fn audio_stream(info: &MediaInfo) -> Option<&jf_core::media::MediaStream> {
    info.streams.iter().find(|s| s.kind == "Audio")
}

impl UniversalAsk {
    /// Can the client play this file as it is? `None` when it can, else
    /// why not (for the log).
    #[must_use]
    pub fn direct_play_blocker(&self, info: &MediaInfo) -> Option<&'static str> {
        let Some(a) = audio_stream(info) else {
            return Some("no audio stream");
        };
        let container = info.container.as_deref();
        let codec = a.codec.as_deref();
        let listed = self.containers.iter().any(|entry| {
            let (c, codecs) = entry.split_once('|').unwrap_or((entry, ""));
            // A bare codec name stands for its usual file (`opus`, `aac`).
            let container_ok = container_allows(c, container)
                || (codecs.is_empty() && codec.is_some_and(|k| file_is_codec(c, container, k)));
            container_ok && list_allows(codecs, codec)
        });
        if !listed {
            return Some("container or codec not supported");
        }
        let bitrate = info.bitrate.or(a.bit_rate);
        if let (Some(max), Some(b)) = (self.max_streaming_bitrate, bitrate)
            && max > 0
            && b > max
        {
            return Some("bitrate too high");
        }
        if let (Some(max), Some(ch)) = (self.max_channels, a.channels)
            && max > 0
            && ch > max
        {
            return Some("too many channels");
        }
        if let (Some(max), Some(r)) = (self.max_sample_rate, a.sample_rate)
            && max > 0
            && r > max
        {
            return Some("sample rate too high");
        }
        if let (Some(max), Some(d)) = (self.max_bit_depth, a.bit_depth)
            && max > 0
            && d > max
        {
            return Some("bit depth too high");
        }
        None
    }

    /// The transcode to make for a client that can't play the file.
    #[must_use]
    pub fn output(&self, info: &MediaInfo) -> AudioOut {
        let a = audio_stream(info);
        let format = Format::pick(
            self.transcoding_container.as_deref(),
            self.audio_codec.as_deref(),
        );
        let src_channels = a.and_then(|a| a.channels).unwrap_or(2);
        let max_channels = self
            .transcoding_channels
            .or(self.max_channels)
            .filter(|c| *c > 0)
            .unwrap_or(2)
            .min(format.max_channels());
        let channels = src_channels.clamp(1, max_channels);
        let bitrate = format.default_bitrate().map(|b| {
            let mut b = b;
            if let Some(ask) = self.audio_bitrate.filter(|x| *x > 0) {
                b = b.min(ask);
            }
            if let Some(max) = self.max_streaming_bitrate.filter(|x| *x > 0) {
                b = b.min(max);
            }
            // Below this, lossy codecs sound broken.
            b.max(32_000)
        });
        let src_rate = a.and_then(|a| a.sample_rate);
        let mut cap = format.max_sample_rate();
        if let Some(m) = self.max_sample_rate.filter(|x| *x > 0) {
            cap = cap.min(m);
        }
        let sample_rate = match (format, src_rate) {
            (Format::Opus | Format::WebmOpus, _) => Some(48_000),
            (_, Some(r)) if r > cap => Some(if cap >= 48_000 { 48_000 } else { cap }),
            (_, None) => Some(cap.min(48_000)),
            _ => None,
        };
        // Lossless output keeps the source's depth unless the client
        // can't take it. (WAV is always 16-bit; lossy has no depth.)
        let src_depth = a.and_then(|a| a.bit_depth).unwrap_or(16);
        let sixteen_bit = format == Format::Flac
            && src_depth > 16
            && self.max_bit_depth.is_some_and(|m| m > 0 && m < src_depth);
        AudioOut {
            format,
            bitrate,
            channels,
            sample_rate,
            sixteen_bit,
        }
    }
}

/// Music over HLS (`TranscodingProtocol=hls`, as Jellyfin Web and the
/// Android TV app ask): the track encoded on the same fixed segment grid
/// as video, by the same segment manager, so a seek starts a new encode
/// at the segment it lands in.
impl UniversalAsk {
    /// The segment container: fMP4 when asked for (`mp4`), else MPEG-TS.
    #[must_use]
    pub fn hls_container(&self) -> crate::types::SegmentContainer {
        match self
            .transcoding_container
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("mp4" | "fmp4" | "m4a") => crate::types::SegmentContainer::Mp4,
            _ => crate::types::SegmentContainer::Ts,
        }
    }

    /// The codec, as asked if HLS players take it in that container.
    #[must_use]
    pub fn hls_codec(&self) -> crate::types::AudioCodec {
        use crate::types::{AudioCodec, SegmentContainer};
        let asked = self
            .audio_codec
            .as_deref()
            .and_then(|c| c.split(',').next())
            .and_then(AudioCodec::parse);
        match (asked, self.hls_container()) {
            (Some(c @ (AudioCodec::Aac | AudioCodec::Mp3 | AudioCodec::Ac3)), _) => c,
            (
                Some(c @ (AudioCodec::Opus | AudioCodec::Flac | AudioCodec::Eac3)),
                SegmentContainer::Mp4,
            ) => c,
            _ => AudioCodec::Aac,
        }
    }

    /// The output sample rate: 48 kHz, or the client's cap below it
    /// (Opus is always 48 kHz).
    #[must_use]
    pub fn hls_sample_rate(&self) -> i32 {
        match (self.hls_codec(), self.max_sample_rate.filter(|r| *r > 0)) {
            (crate::types::AudioCodec::Opus, _) | (_, None) => 48_000,
            (_, Some(cap)) => cap.min(48_000),
        }
    }

    /// The segment grid: whole codec frames at the output rate, so every
    /// cut lands on a frame.
    #[must_use]
    pub fn hls_layout(&self, info: &MediaInfo, segment_seconds: f64) -> crate::segments::Layout {
        use crate::types::AudioCodec;
        let rate = f64::from(self.hls_sample_rate());
        let samples = match self.hls_codec() {
            AudioCodec::Mp3 => 1152.0,
            AudioCodec::Opus => 960.0,
            AudioCodec::Ac3 | AudioCodec::Eac3 => 1536.0,
            AudioCodec::Aac | AudioCodec::Flac => 1024.0,
        };
        let duration = info.run_time_ticks.unwrap_or(0) as f64 / 10_000_000.0;
        crate::segments::Layout::new(duration.max(0.1), Some(rate / samples), segment_seconds)
    }

    /// The encode behind every segment of the playlist.
    #[must_use]
    pub fn hls_spec(
        &self,
        input: PathBuf,
        info: &MediaInfo,
        segment_seconds: f64,
    ) -> crate::command::EncodeSpec {
        let out = self.output(info);
        let codec = self.hls_codec();
        let bitrate = match codec {
            crate::types::AudioCodec::Flac => None,
            _ => Some(out.bitrate.unwrap_or(192_000)),
        };
        crate::command::EncodeSpec {
            input,
            video_in: crate::command::VideoIn::default(),
            audio_index: audio_stream(info).map(|a| a.index),
            layout: self.hls_layout(info, segment_seconds),
            container: self.hls_container(),
            video_out: crate::command::VideoOut::None,
            audio_out: Some(crate::decision::AudioTarget::Encode {
                codec,
                // `output` caps channels for the container; MP3 and AC-3
                // take fewer.
                channels: out.channels.min(codec.max_channels()),
                bitrate,
            }),
            burn_in: None,
            audio_sample_rate: Some(self.hls_sample_rate()),
        }
    }
}

/// Does a bare entry like `opus` or `aac` name this file's format?
fn file_is_codec(entry: &str, container: Option<&str>, codec: &str) -> bool {
    let entry = normalize_codec(entry);
    entry == normalize_codec(codec)
        && match (entry.as_str(), container) {
            ("opus" | "vorbis", Some(c)) => matches!(c, "ogg" | "oga" | "opus"),
            ("aac", Some(c)) => matches!(c, "aac" | "adts"),
            _ => false,
        }
}

/// An output format for transcoded music.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    Mp3,
    /// AAC in ADTS: plays in every browser and phone as a plain stream.
    Aac,
    /// AAC in fragmented MP4, for clients that ask for `mp4`/`m4a`.
    M4a,
    Opus,
    WebmOpus,
    Flac,
    Wav,
}

impl Format {
    /// From `TranscodingContainer` and `AudioCodec`.
    #[must_use]
    pub fn pick(container: Option<&str>, codec: Option<&str>) -> Self {
        let codec = codec
            .and_then(|c| c.split(',').map(str::trim).find(|c| !c.is_empty()))
            .map(normalize_codec);
        let by_codec = |c: &str| match c {
            "aac" => Some(Self::Aac),
            "mp3" => Some(Self::Mp3),
            "opus" => Some(Self::Opus),
            "flac" => Some(Self::Flac),
            "wav" | "pcm_s16le" => Some(Self::Wav),
            _ => None,
        };
        let container = container.map(|c| c.trim().to_ascii_lowercase());
        match container.as_deref() {
            Some("mp3") => Self::Mp3,
            Some("aac" | "adts") => Self::Aac,
            Some("mp4" | "m4a" | "m4b") => Self::M4a,
            Some("ogg" | "oga" | "opus") => Self::Opus,
            Some("webm" | "webma") => Self::WebmOpus,
            Some("flac") => Self::Flac,
            Some("wav") => Self::Wav,
            // `ts` (an HLS habit) or nothing: go by the codec.
            _ => codec.as_deref().and_then(by_codec).unwrap_or(Self::Mp3),
        }
    }

    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Aac => "aac",
            Self::M4a => "m4a",
            Self::Opus => "ogg",
            Self::WebmOpus => "webm",
            Self::Flac => "flac",
            Self::Wav => "wav",
        }
    }

    #[must_use]
    pub fn mime(self) -> &'static str {
        match self {
            Self::Mp3 => "audio/mpeg",
            Self::Aac => "audio/aac",
            Self::M4a => "audio/mp4",
            Self::Opus => "audio/ogg",
            Self::WebmOpus => "audio/webm",
            Self::Flac => "audio/flac",
            Self::Wav => "audio/wav",
        }
    }

    fn encoder(self) -> &'static str {
        match self {
            Self::Mp3 => "libmp3lame",
            Self::Aac | Self::M4a => "aac",
            Self::Opus | Self::WebmOpus => "libopus",
            Self::Flac => "flac",
            Self::Wav => "pcm_s16le",
        }
    }

    fn muxer(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Aac => "adts",
            Self::M4a => "mp4",
            Self::Opus => "ogg",
            Self::WebmOpus => "webm",
            Self::Flac => "flac",
            Self::Wav => "wav",
        }
    }

    fn default_bitrate(self) -> Option<i64> {
        match self {
            Self::Mp3 => Some(320_000),
            Self::Aac | Self::M4a => Some(256_000),
            Self::Opus | Self::WebmOpus => Some(192_000),
            Self::Flac | Self::Wav => None,
        }
    }

    fn max_channels(self) -> i32 {
        match self {
            Self::Mp3 => 2,
            _ => 8,
        }
    }

    fn max_sample_rate(self) -> i32 {
        match self {
            Self::Mp3 => 48_000,
            Self::Opus | Self::WebmOpus => 48_000,
            Self::Aac | Self::M4a => 96_000,
            Self::Flac | Self::Wav => 192_000,
        }
    }
}

/// One music transcode's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AudioOut {
    pub format: Format,
    pub bitrate: Option<i64>,
    pub channels: i32,
    pub sample_rate: Option<i32>,
    /// Lossless output reduced to 16 bits.
    pub sixteen_bit: bool,
}

/// ffmpeg arguments: `input` from `start` seconds, to stdout.
#[must_use]
pub fn args(input: &Path, out: &AudioOut, start: f64) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-hide_banner", "-nostdin", "-nostats", "-loglevel", "error"]
        .iter()
        .map(OsString::from)
        .collect();
    let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    if start > 0.0 {
        push(&["-ss", &crate::segments::secs(start)]);
    }
    push(&["-i"]);
    a.push(input.as_os_str().to_owned());
    let mut push = |items: &[&str]| a.extend(items.iter().map(OsString::from));
    push(&[
        "-map",
        "0:a:0",
        "-vn",
        "-sn",
        "-dn",
        "-map_metadata",
        "-1",
        "-c:a",
        out.format.encoder(),
        "-ac",
        &out.channels.to_string(),
    ]);
    if let Some(b) = out.bitrate {
        push(&["-b:a", &b.to_string()]);
    }
    if let Some(r) = out.sample_rate {
        push(&["-ar", &r.to_string()]);
    }
    if out.sixteen_bit {
        push(&["-sample_fmt", "s16"]);
    }
    if out.format == Format::M4a {
        push(&["-movflags", "frag_keyframe+empty_moov+default_base_moof"]);
    }
    push(&["-f", out.format.muxer(), "pipe:1"]);
    a
}

/// A music transcode on its way to the client.
pub enum AudioStream {
    /// Already transcoded: serve the file, with byte ranges.
    Cached(PathBuf),
    /// Being transcoded: chunks as ffmpeg writes them.
    Live(mpsc::Receiver<std::io::Result<Vec<u8>>>),
}

/// Where a finished transcode of `input` is kept.
#[must_use]
pub fn cache_path(root: &Path, input: &Path, out: &AudioOut) -> PathBuf {
    let (size, mtime) = std::fs::metadata(input)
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
        "audio-v1",
        &input.to_string_lossy(),
        &size.to_string(),
        &mtime.to_string(),
        &format!("{out:?}"),
    ]);
    root.join("audio")
        .join(key)
        .join(format!("0.{}", out.format.extension()))
}

/// Transcode `input` (or find it in the cache). A transcode from the
/// start runs to the end even if the client goes away, so the next play
/// comes from the cache.
///
/// # Errors
/// If ffmpeg can't be started or the cache directory can't be made.
pub async fn stream(
    ffmpeg: &Path,
    root: &Path,
    input: &Path,
    out: &AudioOut,
    start: f64,
    slots: &Arc<Semaphore>,
) -> std::io::Result<AudioStream> {
    let cached = cache_path(root, input, out);
    if start <= 0.0 && cached.exists() {
        cache::touch(&cached);
        return Ok(AudioStream::Cached(cached));
    }
    // Held until ffmpeg exits, including a transcode finishing for the
    // cache after its listener left.
    let permit = slots
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| std::io::Error::other("transcoder shutting down"))?;
    let keep = start <= 0.0;
    let tmp = if keep {
        let dir = cached.parent().unwrap_or(root);
        tokio::fs::create_dir_all(dir).await?;
        Some(dir.join(format!(
            "0.{}.{}-{}.tmp",
            out.format.extension(),
            std::process::id(),
            rand_u32()
        )))
    } else {
        None
    };
    let mut child = tokio::process::Command::new(ffmpeg)
        .args(args(input, out, start))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (tx, rx) = mpsc::channel(16);
    let input = input.to_owned();
    let slots = slots.clone();
    tokio::spawn(async move {
        let err_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf).await;
            buf
        });
        let mut file = match &tmp {
            Some(t) => tokio::fs::File::create(t).await.ok(),
            None => None,
        };
        let mut client = true;
        let mut buf = vec![0u8; 64 * 1024];
        let mut write_failed = false;
        loop {
            match stdout.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if let Some(f) = file.as_mut()
                        && f.write_all(&buf[..n]).await.is_err()
                    {
                        write_failed = true;
                        file = None;
                    }
                    if client && tx.send(Ok(buf[..n].to_vec())).await.is_err() {
                        client = false;
                    }
                    // Nobody listening, and nothing to keep or someone
                    // else waiting for a slot.
                    if !client && (file.is_none() || slots.available_permits() == 0) {
                        file = None;
                        write_failed = true;
                        let _ = child.start_kill();
                        break;
                    }
                }
                Err(e) => {
                    if client {
                        let _ = tx.send(Err(e)).await;
                    }
                    let _ = child.start_kill();
                    break;
                }
            }
        }
        let status = child.wait().await.ok();
        drop(permit);
        let errors = err_task.await.unwrap_or_default();
        let ok = status.is_some_and(|s| s.success()) && !write_failed;
        if !ok {
            let text = String::from_utf8_lossy(&errors);
            tracing::warn!(input = %input.display(), error = %text.trim(), "audio transcode failed");
            if client {
                let _ = tx
                    .send(Err(std::io::Error::other("audio transcode failed")))
                    .await;
            }
        }
        if let Some(t) = tmp {
            if let Some(mut f) = file {
                let _ = f.flush().await;
            }
            if ok {
                let _ = tokio::fs::rename(&t, &cached).await;
            } else {
                let _ = tokio::fs::remove_file(&t).await;
            }
        }
    });
    Ok(AudioStream::Live(rx))
}

/// A little randomness for temporary names, without a dependency.
fn rand_u32() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos()),
    );
    h.finish() as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use jf_core::media::MediaStream;

    fn track(container: &str, codec: &str, rate: i32, bitrate: i64) -> MediaInfo {
        MediaInfo {
            container: Some(container.into()),
            bitrate: Some(bitrate),
            streams: vec![MediaStream {
                kind: "Audio".into(),
                codec: Some(codec.into()),
                channels: Some(2),
                sample_rate: Some(rate),
                ..MediaStream::default()
            }],
            ..MediaInfo::default()
        }
    }

    fn jellify() -> UniversalAsk {
        UniversalAsk {
            containers: "mp3,aac,m4a|aac,m4b|aac,flac,alac,m4a|alac,m4b|alac,wav,opus,ogg"
                .split(',')
                .map(str::to_owned)
                .collect(),
            audio_codec: Some("mp3".into()),
            transcoding_container: Some("mp3".into()),
            max_streaming_bitrate: Some(140_000_000),
            ..UniversalAsk::default()
        }
    }

    #[test]
    fn direct_play_by_container_and_codec() {
        let ask = jellify();
        assert_eq!(
            ask.direct_play_blocker(&track("flac", "flac", 44_100, 900_000)),
            None
        );
        assert_eq!(
            ask.direct_play_blocker(&track("m4a", "aac", 44_100, 256_000)),
            None
        );
        assert_eq!(
            ask.direct_play_blocker(&track("m4a", "alac", 44_100, 900_000)),
            None
        );
        assert_eq!(
            ask.direct_play_blocker(&track("ogg", "opus", 48_000, 128_000)),
            None
        );
        assert!(
            ask.direct_play_blocker(&track("ape", "ape", 44_100, 900_000))
                .is_some()
        );
        assert!(
            ask.direct_play_blocker(&track("dsf", "dsd_lsbf", 2_822_400, 5_600_000))
                .is_some()
        );
    }

    #[test]
    fn hls_caps_channels_and_sample_rate() {
        let info = MediaInfo {
            run_time_ticks: Some(600_000_000),
            streams: vec![jf_core::media::MediaStream {
                kind: "Audio".into(),
                index: 0,
                codec: Some("flac".into()),
                channels: Some(6),
                sample_rate: Some(96_000),
                ..Default::default()
            }],
            ..MediaInfo::default()
        };
        let ask = UniversalAsk {
            transcoding_container: Some("mp4".into()),
            audio_codec: Some("mp3".into()),
            max_channels: Some(8),
            max_sample_rate: Some(44_100),
            ..UniversalAsk::default()
        };
        let spec = ask.hls_spec(PathBuf::from("/m/a.flac"), &info, 3.0);
        assert_eq!(spec.audio_sample_rate, Some(44_100));
        match spec.audio_out {
            Some(crate::decision::AudioTarget::Encode { channels, .. }) => assert_eq!(channels, 2),
            other => panic!("{other:?}"),
        }
        // 1152-sample MP3 frames at 44.1 kHz.
        assert!(
            (spec.layout.segment - 115.0 * 1152.0 / 44_100.0).abs() < 1e-3,
            "{}",
            spec.layout.segment
        );
    }

    #[test]
    fn web_list_refuses_alac() {
        let ask = UniversalAsk {
            containers:
                "opus,webm|opus,ts|mp3,mp3,aac,m4a|aac,m4b|aac,flac,webma,webm|webma,wav,ogg"
                    .split(',')
                    .map(str::to_owned)
                    .collect(),
            ..UniversalAsk::default()
        };
        assert!(
            ask.direct_play_blocker(&track("m4a", "alac", 44_100, 900_000))
                .is_some()
        );
        assert_eq!(
            ask.direct_play_blocker(&track("m4a", "aac", 44_100, 256_000)),
            None
        );
    }

    #[test]
    fn limits() {
        let mut ask = jellify();
        ask.max_streaming_bitrate = Some(320_000);
        assert_eq!(
            ask.direct_play_blocker(&track("flac", "flac", 44_100, 900_000)),
            Some("bitrate too high")
        );
        let out = ask.output(&track("flac", "flac", 96_000, 900_000));
        assert_eq!(out.format, Format::Mp3);
        assert_eq!(out.bitrate, Some(320_000));
        assert_eq!(out.sample_rate, Some(48_000));
        assert_eq!(out.channels, 2);

        let mut hires = track("flac", "flac", 96_000, 3_000_000);
        hires.streams[0].bit_depth = Some(24);
        let mut ask = jellify();
        ask.max_bit_depth = Some(16);
        ask.transcoding_container = Some("flac".into());
        assert_eq!(ask.direct_play_blocker(&hires), Some("bit depth too high"));
        let out = ask.output(&hires);
        assert_eq!(out.format, Format::Flac);
        assert!(out.sixteen_bit);
        assert!(
            args(Path::new("a.flac"), &out, 0.0)
                .iter()
                .any(|a| a == "s16")
        );
        ask.max_bit_depth = None;
        assert!(!ask.output(&hires).sixteen_bit);

        let mut ask = jellify();
        ask.max_sample_rate = Some(48_000);
        assert_eq!(
            ask.direct_play_blocker(&track("flac", "flac", 96_000, 2_000_000)),
            Some("sample rate too high")
        );
    }

    #[test]
    fn formats() {
        assert_eq!(Format::pick(Some("mp4"), Some("aac")), Format::M4a);
        assert_eq!(Format::pick(Some("ts"), Some("aac")), Format::Aac);
        assert_eq!(Format::pick(None, Some("opus")), Format::Opus);
        assert_eq!(Format::pick(Some("webma"), None), Format::WebmOpus);
        assert_eq!(Format::pick(None, None), Format::Mp3);
        let out = AudioOut {
            format: Format::Opus,
            bitrate: Some(192_000),
            channels: 2,
            sample_rate: Some(48_000),
            sixteen_bit: false,
        };
        let a: Vec<String> = args(Path::new("/m/a.flac"), &out, 12.5)
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        let j = a.join(" ");
        assert!(j.contains("-ss 12.500000 -i /m/a.flac"));
        assert!(j.contains("-c:a libopus -ac 2 -b:a 192000 -ar 48000 -f ogg pipe:1"));
    }
}
