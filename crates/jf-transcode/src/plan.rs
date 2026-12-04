//! From a decision to URLs and back.
//!
//! `PlaybackInfo` turns a [`Target`] into a `TranscodingUrl` whose query
//! string carries every choice (upstream's parameter names where they
//! exist). The playlist and segment requests that follow rebuild the same
//! target from that query, so they need no server-side session state and
//! survive restarts.

use std::fmt::Write as _;
use std::path::PathBuf;

use jf_core::media::{MediaInfo, MediaStream};

use crate::command::{BurnIn, EncodeSpec, VideoIn, VideoOut};
use crate::decision::{
    AudioTarget, DEFAULT_MAX_BITRATE, EncoderSupport, Target, VideoTarget, chosen_audio, main_video,
};
use crate::ladder::{self, Level};
use crate::profile::normalize_codec;
use crate::segments::{self, Layout, Variant};
use crate::types::{AudioCodec, HdrHandling, SegmentContainer, VideoCodec, is_hdr};

/// The stream settings in a transcoding URL.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamParams {
    pub video_codec: Vec<String>,
    pub audio_codec: Vec<String>,
    pub max_streaming_bitrate: Option<i64>,
    pub video_bitrate: Option<i64>,
    pub audio_bitrate: Option<i64>,
    pub max_width: Option<i32>,
    pub max_height: Option<i32>,
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_index: Option<i32>,
    /// `Encode` burns the subtitle in.
    pub subtitle_method: Option<String>,
    pub segment_container: Option<String>,
    pub max_audio_channels: Option<i32>,
    pub allow_video_stream_copy: bool,
    pub allow_audio_stream_copy: bool,
    /// Ours: keep HDR (`true`) or tone map to SDR (`false`).
    pub keep_hdr: bool,
}

impl StreamParams {
    /// Read from a query. `get` looks a name up case-insensitively.
    pub fn from_query(get: impl Fn(&str) -> Option<String>) -> Self {
        let list = |n: &str| -> Vec<String> {
            get(n)
                .map(|v| {
                    v.split(',')
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default()
        };
        let int = |n: &str| get(n).and_then(|v| v.trim().parse::<i64>().ok());
        let int32 = |n: &str| int(n).and_then(|v| i32::try_from(v).ok());
        let flag = |n: &str, d: bool| get(n).map_or(d, |v| v.eq_ignore_ascii_case("true"));
        Self {
            video_codec: list("VideoCodec"),
            audio_codec: list("AudioCodec"),
            max_streaming_bitrate: int("MaxStreamingBitrate"),
            video_bitrate: int("VideoBitrate"),
            audio_bitrate: int("AudioBitrate"),
            max_width: int32("MaxWidth"),
            max_height: int32("MaxHeight"),
            audio_stream_index: int32("AudioStreamIndex"),
            subtitle_stream_index: int32("SubtitleStreamIndex"),
            subtitle_method: get("SubtitleMethod"),
            segment_container: get("SegmentContainer"),
            max_audio_channels: int32("TranscodingMaxAudioChannels")
                .or_else(|| int32("MaxAudioChannels")),
            allow_video_stream_copy: flag("AllowVideoStreamCopy", true),
            allow_audio_stream_copy: flag("AllowAudioStreamCopy", true),
            keep_hdr: flag("KeepHdr", false),
        }
    }

    /// The parameters that reproduce `t`.
    #[must_use]
    pub fn from_target(t: &Target, info: &MediaInfo) -> Self {
        let video = main_video(info);
        let (video_codec, keep_hdr, max_w, max_h) = match &t.video {
            VideoTarget::Copy => (
                video
                    .and_then(|v| v.codec.clone())
                    .map(|c| normalize_codec(&c))
                    .unwrap_or_default(),
                false,
                None,
                None,
            ),
            VideoTarget::Encode {
                codec,
                hdr,
                max_width,
                max_height,
            } => (
                codec.name().to_owned(),
                *hdr == HdrHandling::Keep,
                *max_width,
                *max_height,
            ),
        };
        let audio = chosen_audio(info, t.audio_stream_index);
        let (audio_codec, channels, audio_bitrate) = match t.audio {
            Some(AudioTarget::Copy) | None => (
                audio
                    .and_then(|a| a.codec.clone())
                    .map(|c| normalize_codec(&c))
                    .unwrap_or_default(),
                None,
                None,
            ),
            Some(AudioTarget::Encode {
                codec,
                channels,
                bitrate,
            }) => (codec.name().to_owned(), Some(channels), bitrate),
        };
        Self {
            video_codec: vec![video_codec],
            audio_codec: vec![audio_codec],
            max_streaming_bitrate: Some(t.max_bitrate),
            video_bitrate: None,
            audio_bitrate,
            max_width: max_w,
            max_height: max_h,
            audio_stream_index: t.audio_stream_index,
            subtitle_stream_index: t.burn_subtitle_index,
            subtitle_method: t.burn_subtitle_index.map(|_| "Encode".to_owned()),
            segment_container: Some(t.container.extension().to_owned()),
            max_audio_channels: channels,
            allow_video_stream_copy: matches!(t.video, VideoTarget::Copy),
            allow_audio_stream_copy: matches!(t.audio, Some(AudioTarget::Copy)),
            keep_hdr,
        }
    }

    /// As a query string (no leading `?`).
    #[must_use]
    pub fn to_query(&self) -> String {
        let mut q = String::new();
        let mut add = |k: &str, v: &str| {
            if !q.is_empty() {
                q.push('&');
            }
            let _ = write!(q, "{k}={}", encode(v));
        };
        if !self.video_codec.is_empty() {
            add("VideoCodec", &self.video_codec.join(","));
        }
        if !self.audio_codec.is_empty() {
            add("AudioCodec", &self.audio_codec.join(","));
        }
        if let Some(v) = self.max_streaming_bitrate {
            add("MaxStreamingBitrate", &v.to_string());
        }
        if let Some(v) = self.video_bitrate {
            add("VideoBitrate", &v.to_string());
        }
        if let Some(v) = self.audio_bitrate {
            add("AudioBitrate", &v.to_string());
        }
        if let Some(v) = self.max_width {
            add("MaxWidth", &v.to_string());
        }
        if let Some(v) = self.max_height {
            add("MaxHeight", &v.to_string());
        }
        if let Some(v) = self.audio_stream_index {
            add("AudioStreamIndex", &v.to_string());
        }
        if let Some(v) = self.subtitle_stream_index {
            add("SubtitleStreamIndex", &v.to_string());
        }
        if let Some(v) = &self.subtitle_method {
            add("SubtitleMethod", v);
        }
        if let Some(v) = &self.segment_container {
            add("SegmentContainer", v);
        }
        if let Some(v) = self.max_audio_channels {
            add("TranscodingMaxAudioChannels", &v.to_string());
        }
        add(
            "AllowVideoStreamCopy",
            if self.allow_video_stream_copy {
                "true"
            } else {
                "false"
            },
        );
        add(
            "AllowAudioStreamCopy",
            if self.allow_audio_stream_copy {
                "true"
            } else {
                "false"
            },
        );
        if self.keep_hdr {
            add("KeepHdr", "true");
        }
        q
    }

    /// Rebuild the target for `info`. Also accepts URLs that clients
    /// built themselves, as upstream does.
    #[must_use]
    pub fn target(&self, info: &MediaInfo, enc: EncoderSupport, copy_ready: bool) -> Target {
        let container = match self
            .segment_container
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("mp4" | "fmp4" | "m4s") => SegmentContainer::Mp4,
            _ => SegmentContainer::Ts,
        };
        let video = main_video(info);
        let audio = chosen_audio(info, self.audio_stream_index);
        let max_bitrate = self
            .max_streaming_bitrate
            .or_else(|| {
                self.video_bitrate
                    .map(|v| v + self.audio_bitrate.unwrap_or(192_000))
            })
            .filter(|b| *b > 0)
            .unwrap_or(DEFAULT_MAX_BITRATE);
        let burn = self
            .subtitle_method
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("Encode"))
            .then_some(self.subtitle_stream_index)
            .flatten()
            .filter(|i| *i >= 0);
        let src_codec = video.and_then(|v| v.codec.as_deref()).map(normalize_codec);
        let wanted: Vec<String> = self
            .video_codec
            .iter()
            .map(|c| normalize_codec(c))
            .collect();
        let copy = copy_ready
            && self.allow_video_stream_copy
            && burn.is_none()
            && src_codec.as_ref().is_some_and(|c| wanted.contains(c))
            && (src_codec.as_deref() == Some("h264") || container == SegmentContainer::Mp4)
            && info.bitrate.is_none_or(|b| b <= max_bitrate)
            && !video.is_some_and(|v| v.is_interlaced)
            // A copy keeps the source size, so it must fit the asked limits.
            && self
                .max_width
                .is_none_or(|m| video.and_then(|v| v.width).is_some_and(|w| w <= m))
            && self
                .max_height
                .is_none_or(|m| video.and_then(|v| v.height).is_some_and(|h| h <= m));
        let mut container = container;
        let video_target = if copy {
            VideoTarget::Copy
        } else {
            let client: Vec<VideoCodec> =
                wanted.iter().filter_map(|c| VideoCodec::parse(c)).collect();
            let order = enc.order(&client);
            let src_hdr = is_hdr(video.and_then(|v| v.video_range_type.as_deref()));
            // Keeping HDR wins over the codec preference.
            let codec = (src_hdr && self.keep_hdr)
                .then(|| order.iter().copied().find(|c| enc.ten_bit_for(*c)))
                .flatten()
                .or_else(|| order.first().copied())
                .unwrap_or(VideoCodec::H264);
            if codec != VideoCodec::H264 {
                container = SegmentContainer::Mp4;
            }
            let hdr = if !src_hdr {
                HdrHandling::Sdr
            } else if self.keep_hdr && enc.ten_bit_for(codec) {
                HdrHandling::Keep
            } else {
                HdrHandling::Tonemap
            };
            VideoTarget::Encode {
                codec,
                hdr,
                max_width: self.max_width,
                max_height: self.max_height,
            }
        };
        let audio_target = audio.map(|a| {
            let src = a.codec.as_deref().map(normalize_codec);
            let channels = a.channels.unwrap_or(2);
            let wanted_audio: Vec<String> = self
                .audio_codec
                .iter()
                .map(|c| c.to_ascii_lowercase())
                .collect();
            let fits = src
                .as_deref()
                .and_then(AudioCodec::parse)
                .is_some_and(|c| c.fits(container));
            let copy_audio = self.allow_audio_stream_copy
                && fits
                && src
                    .as_ref()
                    .is_some_and(|c| wanted_audio.is_empty() || wanted_audio.contains(c))
                && self.max_audio_channels.is_none_or(|m| channels <= m);
            if copy_audio {
                AudioTarget::Copy
            } else {
                let codec = wanted_audio
                    .iter()
                    .filter_map(|c| AudioCodec::parse(c))
                    .find(|c| c.fits(container))
                    .unwrap_or(AudioCodec::Aac);
                let ch = channels
                    .min(self.max_audio_channels.unwrap_or(i32::MAX))
                    .min(codec.max_channels())
                    .max(1);
                AudioTarget::Encode {
                    codec,
                    channels: ch,
                    bitrate: self.audio_bitrate.or_else(|| codec.bitrate(ch)),
                }
            }
        });
        Target {
            container,
            video: video_target,
            audio: audio_target,
            audio_stream_index: audio.map(|a| a.index),
            burn_subtitle_index: burn,
            max_bitrate,
        }
    }
}

fn encode(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b',') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// The audio bitrate a target spends (for budgets and BANDWIDTH).
#[must_use]
pub fn audio_bitrate(t: &Target, info: &MediaInfo) -> i64 {
    match t.audio {
        Some(AudioTarget::Encode { bitrate, .. }) => bitrate.unwrap_or(1_000_000),
        Some(AudioTarget::Copy) => chosen_audio(info, t.audio_stream_index)
            .and_then(|a| a.bit_rate)
            .unwrap_or(640_000),
        None => 0,
    }
}

/// Frame rate of the main video stream.
#[must_use]
pub fn fps(info: &MediaInfo) -> Option<f64> {
    main_video(info).and_then(|v| v.real_frame_rate.or(v.average_frame_rate))
}

/// The segment grid for a file.
#[must_use]
pub fn layout(info: &MediaInfo, segment_seconds: f64) -> Layout {
    let duration = info.run_time_ticks.unwrap_or(0) as f64 / 10_000_000.0;
    Layout::new(duration.max(0.1), fps(info), segment_seconds)
}

/// The segment grid for a target: cut at the source's keyframes for a
/// copy (which needs them), the fixed grid otherwise.
#[must_use]
pub fn layout_for(
    t: &Target,
    info: &MediaInfo,
    keyframes: Option<&[f64]>,
    segment_seconds: f64,
) -> Layout {
    match (&t.video, keyframes) {
        (VideoTarget::Copy, Some(kf)) => {
            let duration = info.run_time_ticks.unwrap_or(0) as f64 / 10_000_000.0;
            Layout::keyframes(duration.max(0.1), kf, segment_seconds)
        }
        _ => layout(info, segment_seconds),
    }
}

/// The levels on offer: the ladder for an encode, one level for a copy.
#[must_use]
pub fn levels(t: &Target, info: &MediaInfo, max_levels: usize) -> Vec<Level> {
    let v = main_video(info);
    let (w, h) = (
        v.and_then(|v| v.width).unwrap_or(1920),
        v.and_then(|v| v.height).unwrap_or(1080),
    );
    match &t.video {
        VideoTarget::Copy => vec![Level {
            width: w,
            height: h,
            video_bitrate: info.bitrate.unwrap_or(t.max_bitrate),
        }],
        VideoTarget::Encode {
            codec,
            hdr,
            max_width,
            max_height,
        } => ladder::build(
            ladder::Source {
                width: w,
                height: h,
                fps: fps(info).unwrap_or(24.0),
                bitrate: info.bitrate,
                complexity: ladder::complexity(
                    h,
                    fps(info).unwrap_or(24.0),
                    source_video_bitrate(info),
                    source_efficiency(v.and_then(|v| v.codec.as_deref())),
                ),
            },
            *codec,
            *hdr,
            t.max_bitrate,
            audio_bitrate(t, info),
            *max_width,
            *max_height,
            max_levels,
        ),
    }
}

/// The main video's bitrate: its own, else the file's less its audio.
fn source_video_bitrate(info: &MediaInfo) -> Option<i64> {
    let v = main_video(info)?;
    v.bit_rate.or_else(|| {
        let audio: i64 = info
            .streams
            .iter()
            .filter(|s| s.kind == "Audio")
            .map(|s| s.bit_rate.unwrap_or(0))
            .sum();
        info.bitrate.map(|b| b - audio).filter(|b| *b > 0)
    })
}

/// Bits a source codec needs relative to H.264 for the same picture.
fn source_efficiency(codec: Option<&str>) -> f64 {
    match codec.map(normalize_codec).as_deref() {
        Some("hevc") => VideoCodec::Hevc.efficiency(),
        Some("av1") => VideoCodec::Av1.efficiency(),
        Some("vp9") => 0.7,
        Some("mpeg2video") => 2.0,
        Some("vc1" | "mpeg4" | "msmpeg4v3") => 1.4,
        _ => 1.0,
    }
}

/// The master playlist's variants; `uri(i)` names level `i`'s playlist.
#[must_use]
pub fn variants(
    t: &Target,
    info: &MediaInfo,
    levels: &[Level],
    uri: impl Fn(usize) -> String,
) -> Vec<Variant> {
    let audio = chosen_audio(info, t.audio_stream_index);
    let audio_codec = match t.audio {
        Some(AudioTarget::Encode { codec, .. }) => Some(codec.name().to_owned()),
        Some(AudioTarget::Copy) => audio.and_then(|a| a.codec.clone()),
        None => None,
    };
    let audio_str = audio_codec
        .as_deref()
        .and_then(segments::audio_codec_string);
    let ab = audio_bitrate(t, info);
    let f = fps(info);
    let v = main_video(info);
    levels
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let (video_str, range) = match &t.video {
                VideoTarget::Copy => (
                    match v
                        .and_then(|v| v.codec.as_deref())
                        .map(normalize_codec)
                        .as_deref()
                    {
                        Some("h264") => segments::source_h264_codec_string(
                            v.and_then(|v| v.profile.as_deref()),
                            v.and_then(|v| v.level),
                        ),
                        _ => None,
                    },
                    range_tag(v, false),
                ),
                VideoTarget::Encode { codec, hdr, .. } => (
                    Some(segments::video_codec_string(
                        *codec,
                        l,
                        f.unwrap_or(24.0),
                        *hdr,
                    )),
                    range_tag(v, *hdr == HdrHandling::Keep),
                ),
            };
            let codecs = match (video_str, audio_str) {
                (Some(v), Some(a)) => Some(format!("{v},{a}")),
                (Some(v), None) if audio.is_none() => Some(v),
                _ => None,
            };
            let total = l.video_bitrate + ab;
            Variant {
                uri: uri(i),
                bandwidth: total * 12 / 10,
                average_bandwidth: Some(total),
                width: Some(l.width),
                height: Some(l.height),
                frame_rate: f,
                codecs,
                video_range: Some(range),
            }
        })
        .collect()
}

fn range_tag(v: Option<&MediaStream>, kept: bool) -> &'static str {
    if !kept {
        return "SDR";
    }
    match v.and_then(|v| v.color_transfer.as_deref()) {
        Some("arib-std-b67") => "HLG",
        _ => "PQ",
    }
}

/// What a level's encode needs to know.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn encode_spec(
    input: PathBuf,
    info: &MediaInfo,
    t: &Target,
    level: Level,
    layout: Layout,
    external_subtitles: &[MediaStream],
    fonts_dir: Option<PathBuf>,
) -> EncodeSpec {
    let v = main_video(info);
    let video_in = VideoIn {
        index: v.map_or(0, |v| v.index),
        codec: v.and_then(|v| v.codec.clone()).unwrap_or_default(),
        pix_fmt: v.and_then(|v| v.pixel_format.clone()),
        width: v.and_then(|v| v.width).unwrap_or(level.width),
        height: v.and_then(|v| v.height).unwrap_or(level.height),
        interlaced: v.is_some_and(|v| v.is_interlaced),
        range_type: v.and_then(|v| v.video_range_type.clone()),
        color_transfer: v.and_then(|v| v.color_transfer.clone()),
    };
    let video_out = match &t.video {
        VideoTarget::Copy => VideoOut::Copy,
        VideoTarget::Encode { codec, hdr, .. } => VideoOut::Encode {
            codec: *codec,
            hdr: *hdr,
            level,
        },
    };
    let burn_in = t.burn_subtitle_index.and_then(|idx| {
        if let Some(s) = info
            .streams
            .iter()
            .find(|s| s.kind == "Subtitle" && s.index == idx)
        {
            if s.is_text_subtitle_stream {
                let ordinal = info
                    .streams
                    .iter()
                    .filter(|x| x.kind == "Subtitle" && x.index < idx)
                    .count();
                Some(BurnIn::EmbeddedText {
                    subtitle_ordinal: ordinal,
                    fonts_dir: fonts_dir.clone(),
                })
            } else {
                Some(BurnIn::Bitmap { index: idx })
            }
        } else {
            external_subtitles
                .iter()
                .find(|s| s.index == idx && s.is_text_subtitle_stream)
                .and_then(|s| s.path.clone())
                .map(|p| BurnIn::ExternalText {
                    path: PathBuf::from(p),
                    fonts_dir: fonts_dir.clone(),
                })
        }
    });
    EncodeSpec {
        input,
        video_in,
        audio_index: t.audio.and(t.audio_stream_index),
        layout,
        container: t.container,
        video_out,
        audio_out: t.audio,
        burn_in,
        audio_sample_rate: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::{PlaybackRequest, decide};
    use crate::profile::DeviceProfile;

    fn info() -> MediaInfo {
        let v = MediaStream {
            kind: "Video".into(),
            index: 0,
            codec: Some("hevc".into()),
            width: Some(3840),
            height: Some(2160),
            real_frame_rate: Some(23.976),
            video_range_type: Some("HDR10".into()),
            pixel_format: Some("yuv420p10le".into()),
            ..MediaStream::default()
        };
        let a = MediaStream {
            kind: "Audio".into(),
            index: 1,
            codec: Some("truehd".into()),
            channels: Some(8),
            is_default: true,
            ..MediaStream::default()
        };
        let s = MediaStream {
            kind: "Subtitle".into(),
            index: 2,
            codec: Some("hdmv_pgs_subtitle".into()),
            ..MediaStream::default()
        };
        MediaInfo {
            container: Some("mkv".into()),
            bitrate: Some(60_000_000),
            run_time_ticks: Some(2 * 3600 * 10_000_000),
            streams: vec![v, a, s],
            ..MediaInfo::default()
        }
    }

    #[test]
    fn a_decision_survives_the_round_trip_through_a_url() {
        let p: DeviceProfile = serde_json::from_str(
            r#"{"TranscodingProfiles":[{"Container":"ts","Type":"Video","Protocol":"hls",
               "VideoCodec":"h264","AudioCodec":"aac,ac3","MaxAudioChannels":"6"}]}"#,
        )
        .unwrap();
        let req = PlaybackRequest {
            max_streaming_bitrate: Some(20_000_000),
            subtitle_stream_index: Some(2),
            ..PlaybackRequest::default()
        };
        let i = info();
        let d = decide(&i, &p, &req, EncoderSupport::CPU);
        let t = d.target.unwrap();
        let q = StreamParams::from_target(&t, &i).to_query();
        assert!(q.contains("VideoCodec=h264"));
        assert!(q.contains("SubtitleMethod=Encode"));
        let parsed = crate::plan::StreamParams::from_query(|n| {
            q.split('&').find_map(|kv| {
                let (k, v) = kv.split_once('=')?;
                k.eq_ignore_ascii_case(n).then(|| v.replace("%2C", ","))
            })
        });
        assert_eq!(parsed.target(&i, EncoderSupport::CPU, false), t);

        let levels = levels(&t, &i, 4);
        assert_eq!(levels[0].height, 2160);
        let vs = variants(&t, &i, &levels, |n| format!("hls1/{n}/main.m3u8"));
        assert_eq!(vs[0].codecs.as_deref(), Some("avc1.640033,mp4a.40.2"));
        assert_eq!(vs[0].video_range, Some("SDR"));

        let spec = encode_spec(
            "/m/a.mkv".into(),
            &i,
            &t,
            levels[1],
            layout(&i, 3.0),
            &[],
            None,
        );
        assert!(matches!(spec.burn_in, Some(BurnIn::Bitmap { index: 2 })));
        assert_eq!(spec.layout.frames, Some(72));
        assert_eq!(spec.audio_index, Some(1));
    }

    #[test]
    fn copy_only_within_the_asked_size() {
        let i = info();
        let q = |extra: &str| {
            let url = format!(
                "VideoCodec=hevc&SegmentContainer=mp4&MaxStreamingBitrate=100000000{extra}"
            );
            StreamParams::from_query(|n| {
                url.split('&').find_map(|kv| {
                    let (k, v) = kv.split_once('=')?;
                    k.eq_ignore_ascii_case(n).then(|| v.to_owned())
                })
            })
        };
        let enc = EncoderSupport::CPU;
        assert_eq!(q("").target(&i, enc, true).video, VideoTarget::Copy);
        assert!(!matches!(
            q("&MaxWidth=1920").target(&i, enc, true).video,
            VideoTarget::Copy
        ));
        assert!(!matches!(
            q("&MaxHeight=1080").target(&i, enc, true).video,
            VideoTarget::Copy
        ));
        assert_eq!(
            q("&MaxWidth=3840").target(&i, enc, true).video,
            VideoTarget::Copy
        );
    }

    #[test]
    fn keeping_hdr_wins_over_the_av1_preference() {
        let i = info();
        let url = "VideoCodec=hevc,av1&KeepHdr=true&AllowVideoStreamCopy=false";
        let p = StreamParams::from_query(|n| {
            url.split('&').find_map(|kv| {
                let (k, v) = kv.split_once('=')?;
                k.eq_ignore_ascii_case(n).then(|| v.to_owned())
            })
        });
        let enc = EncoderSupport {
            hevc: true,
            av1: true,
            ten_bit: true,
            av1_ten_bit: false,
            prefer_av1: true,
        };
        let VideoTarget::Encode { codec, hdr, .. } = p.target(&i, enc, false).video else {
            panic!("expected an encode");
        };
        assert_eq!((codec, hdr), (VideoCodec::Hevc, HdrHandling::Keep));
        let both = EncoderSupport {
            av1_ten_bit: true,
            ..enc
        };
        let VideoTarget::Encode { codec, hdr, .. } = p.target(&i, both, false).video else {
            panic!("expected an encode");
        };
        assert_eq!((codec, hdr), (VideoCodec::Av1, HdrHandling::Keep));
    }
}
