//! Direct play, direct stream (remux) or transcode: the choice upstream's
//! `StreamBuilder` makes, from the file's streams and the client's
//! `DeviceProfile`.
//!
//! The order of preference is the cheapest that works:
//! 1. direct play: the client gets the file as it is;
//! 2. direct stream: the video is copied into HLS segments and only the
//!    audio (if anything) is re-encoded, which is light CPU work;
//! 3. transcode: video is re-encoded on the GPU.

use jf_core::media::{MediaInfo, MediaStream};

use crate::conditions::{Subject, failure_reason, holds};
use crate::profile::{
    CodecProfile, DeviceProfile, TranscodingProfile, container_allows, list_allows, normalize_codec,
};
use crate::reason::TranscodeReason;
use crate::types::{AudioCodec, HdrHandling, SegmentContainer, VideoCodec, is_hdr};

/// Used when neither the request nor the profile caps the bitrate.
pub const DEFAULT_MAX_BITRATE: i64 = 120_000_000;

/// The playback request's own switches (query string of `PlaybackInfo`).
#[derive(Debug, Clone)]
pub struct PlaybackRequest {
    pub max_streaming_bitrate: Option<i64>,
    pub audio_stream_index: Option<i32>,
    /// `Some(-1)` turns subtitles off.
    pub subtitle_stream_index: Option<i32>,
    pub max_audio_channels: Option<i32>,
    pub enable_direct_play: bool,
    pub enable_direct_stream: bool,
    pub enable_transcoding: bool,
    pub allow_video_stream_copy: bool,
    pub allow_audio_stream_copy: bool,
    /// Upstream's `AlwaysBurnInSubtitleWhenTranscoding`: when the file is
    /// transcoded anyway, burn the subtitle in. It never forces a transcode.
    pub always_burn_in_when_transcoding: bool,
    /// The user's own resolution cap (picture height), whatever the
    /// client could play.
    pub max_height: Option<i32>,
    /// The client's player ignores mp4 edit lists (Firefox): copied video
    /// with B-frames in fMP4 would show late there.
    pub ignores_edit_lists: bool,
}

impl Default for PlaybackRequest {
    fn default() -> Self {
        Self {
            max_streaming_bitrate: None,
            audio_stream_index: None,
            subtitle_stream_index: None,
            max_audio_channels: None,
            enable_direct_play: true,
            enable_direct_stream: true,
            enable_transcoding: true,
            allow_video_stream_copy: true,
            allow_audio_stream_copy: true,
            always_burn_in_when_transcoding: false,
            max_height: None,
            ignores_edit_lists: false,
        }
    }
}

/// What this server can encode, from the hardware self-test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderSupport {
    pub hevc: bool,
    pub av1: bool,
    /// 10-bit HEVC, needed to keep HDR in HEVC.
    pub ten_bit: bool,
    /// 10-bit AV1, needed to keep HDR in AV1.
    pub av1_ten_bit: bool,
    /// Among the codecs a client takes, pick AV1, then HEVC, then H.264
    /// (better picture per bit), instead of the client's own order.
    pub prefer_av1: bool,
}

impl EncoderSupport {
    /// H.264 only: what the CPU does quickly.
    pub const CPU: Self = Self {
        hevc: false,
        av1: false,
        ten_bit: false,
        av1_ten_bit: false,
        prefer_av1: false,
    };

    fn can(self, c: VideoCodec) -> bool {
        match c {
            VideoCodec::H264 => true,
            VideoCodec::Hevc => self.hevc,
            VideoCodec::Av1 => self.av1,
        }
    }

    /// Can this codec carry 10-bit HDR?
    #[must_use]
    pub fn ten_bit_for(self, c: VideoCodec) -> bool {
        match c {
            VideoCodec::H264 => false,
            VideoCodec::Hevc => self.ten_bit,
            VideoCodec::Av1 => self.av1_ten_bit,
        }
    }

    /// The codecs to encode from `client` (the client's list, in its
    /// order), best first: those we can encode, reordered AV1 first when
    /// `prefer_av1` is set.
    #[must_use]
    pub fn order(self, client: &[VideoCodec]) -> Vec<VideoCodec> {
        let mut v: Vec<VideoCodec> = client.iter().copied().filter(|c| self.can(*c)).collect();
        if self.prefer_av1 {
            let rank = |c: &VideoCodec| match c {
                VideoCodec::Av1 => 0,
                VideoCodec::Hevc => 1,
                VideoCodec::H264 => 2,
            };
            v.sort_by_key(rank);
        }
        v
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayMethod {
    DirectPlay,
    DirectStream,
    Transcode,
}

impl PlayMethod {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DirectPlay => "DirectPlay",
            Self::DirectStream => "DirectStream",
            Self::Transcode => "Transcode",
        }
    }
}

/// How the chosen subtitle track reaches the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleDelivery {
    /// A separate file the client downloads (text formats).
    External,
    /// Left in the container (direct play of e.g. MKV).
    Embed,
    /// A subtitle playlist in the HLS manifest.
    Hls,
    /// Burned into the video; forces a transcode.
    Encode,
}

impl SubtitleDelivery {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::External => "External",
            Self::Embed => "Embed",
            Self::Hls => "Hls",
            Self::Encode => "Encode",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum VideoTarget {
    Copy,
    Encode {
        codec: VideoCodec,
        hdr: HdrHandling,
        /// From the client's codec profile for `codec`.
        max_width: Option<i32>,
        max_height: Option<i32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioTarget {
    Copy,
    Encode {
        codec: AudioCodec,
        channels: i32,
        bitrate: Option<i64>,
    },
}

/// What to produce when the file is not played as it is.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub container: SegmentContainer,
    pub video: VideoTarget,
    pub audio: Option<AudioTarget>,
    /// The audio stream (ffprobe index) to use.
    pub audio_stream_index: Option<i32>,
    /// A subtitle stream (ffprobe index, or external) to burn in.
    pub burn_subtitle_index: Option<i32>,
    /// Total bitrate cap for the stream.
    pub max_bitrate: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub method: PlayMethod,
    pub reasons: Vec<TranscodeReason>,
    pub target: Option<Target>,
    pub subtitle: Option<SubtitleDelivery>,
}

/// The audio stream a request plays: the asked-for one, else the default,
/// else the first.
#[must_use]
pub fn chosen_audio(info: &MediaInfo, requested: Option<i32>) -> Option<&MediaStream> {
    let audio = || info.streams.iter().filter(|s| s.kind == "Audio");
    requested
        .and_then(|i| audio().find(|s| s.index == i))
        .or_else(|| audio().find(|s| s.is_default))
        .or_else(|| audio().next())
}

/// The first video stream that is real video (not cover art).
#[must_use]
pub fn main_video(info: &MediaInfo) -> Option<&MediaStream> {
    info.streams.iter().find(|s| s.kind == "Video")
}

fn video_profiles<'a>(
    p: &'a DeviceProfile,
    codec: Option<&str>,
    container: Option<&str>,
) -> impl Iterator<Item = &'a CodecProfile> {
    codec_profiles(p, "Video", codec, container)
}

fn codec_profiles<'a>(
    p: &'a DeviceProfile,
    kind: &'static str,
    codec: Option<&str>,
    container: Option<&str>,
) -> impl Iterator<Item = &'a CodecProfile> {
    let codec = codec.map(str::to_owned);
    let container = container.map(str::to_owned);
    p.codec_profiles.iter().filter(move |cp| {
        cp.kind.eq_ignore_ascii_case(kind)
            && list_allows(&cp.codec, codec.as_deref())
            && container_allows(&cp.container, container.as_deref())
    })
}

/// Check every applicable codec profile's conditions; collect reasons.
fn check_codec_profiles<'a>(
    profiles: impl Iterator<Item = &'a CodecProfile>,
    subject: &Subject<'_>,
    is_video: bool,
    reasons: &mut Vec<TranscodeReason>,
) {
    for cp in profiles {
        if !cp.apply_conditions.iter().all(|c| holds(c, subject)) {
            continue;
        }
        for c in &cp.conditions {
            if !holds(c, subject) {
                reasons.push(failure_reason(&c.property, is_video));
            }
        }
    }
}

/// The client's HLS video transcoding profile (or its first video one).
fn transcoding_profile(p: &DeviceProfile) -> Option<&TranscodingProfile> {
    let video = || {
        p.transcoding_profiles
            .iter()
            .filter(|t| t.kind.eq_ignore_ascii_case("Video"))
    };
    video()
        .find(|t| t.protocol.eq_ignore_ascii_case("hls"))
        .or_else(|| video().next())
}

/// How the client can get subtitle `sub`, if at all without burning in.
/// The same choice `PlaybackInfo` reports per stream
/// (`jf_subtitles::delivery::choose`, upstream's `GetSubtitleProfile`), so
/// the plan and the advertised delivery method never disagree.
fn subtitle_delivery(
    p: &DeviceProfile,
    sub: &MediaStream,
    container: Option<&str>,
    transcoding: bool,
) -> Option<SubtitleDelivery> {
    use jf_subtitles::delivery::{self, Method};
    let profiles: Vec<delivery::SubtitleProfile> = p
        .subtitle_profiles
        .iter()
        .filter_map(|sp| {
            let method = match sp.method.to_ascii_lowercase().as_str() {
                "embed" => Method::Embed,
                "external" => Method::External,
                "hls" => Method::Hls,
                "encode" => Method::Encode,
                "drop" => Method::Drop,
                _ => return None,
            };
            Some(delivery::SubtitleProfile {
                format: Some(sp.format.clone()),
                method,
                language: None,
                container: Some(sp.container.clone()).filter(|c| !c.is_empty()),
            })
        })
        .collect();
    let play = if transcoding {
        delivery::PlayMethod::Transcode
    } else {
        delivery::PlayMethod::DirectPlay
    };
    // Transcodes are HLS here.
    match delivery::choose(sub, &profiles, play, container, true).method {
        Method::Embed => Some(SubtitleDelivery::Embed),
        Method::External => Some(SubtitleDelivery::External),
        Method::Hls => Some(SubtitleDelivery::Hls),
        Method::Encode | Method::Drop => None,
    }
}

/// Total bitrates at or under this are a thin connection (a phone on
/// mobile data, a hotel): stereo audio at a low rate, Opus where the
/// client takes it, so the picture keeps most of the bits.
pub const LOW_BANDWIDTH: i64 = 3_000_000;

/// Stereo audio for a thin connection of `total` bits/s.
#[must_use]
pub fn low_audio_bitrate(codec: AudioCodec, total: i64) -> i64 {
    let opus = codec == AudioCodec::Opus;
    match (total <= 1_000_000, opus) {
        (true, true) => 48_000,
        (true, false) => 96_000,
        (false, true) => 96_000,
        (false, false) => 128_000,
    }
}

/// Decide how `info` should reach a client with profile `p`.
#[must_use]
pub fn decide(
    info: &MediaInfo,
    p: &DeviceProfile,
    req: &PlaybackRequest,
    encoders: EncoderSupport,
) -> Decision {
    let max_bitrate = req
        .max_streaming_bitrate
        .or(p.max_streaming_bitrate)
        .filter(|b| *b > 0)
        .unwrap_or(DEFAULT_MAX_BITRATE);
    let video = main_video(info);
    let audio = chosen_audio(info, req.audio_stream_index);
    let container = info.container.as_deref();
    let video_codec = video.and_then(|v| v.codec.as_deref()).map(normalize_codec);
    let audio_codec = audio.and_then(|a| a.codec.as_deref()).map(normalize_codec);
    let first_audio = info.streams.iter().find(|s| s.kind == "Audio");
    let subject = Subject {
        video,
        audio,
        container_bitrate: info.bitrate,
        num_audio_streams: Some(info.streams.iter().filter(|s| s.kind == "Audio").count() as i64),
        num_video_streams: Some(info.streams.iter().filter(|s| s.kind == "Video").count() as i64),
        is_secondary_audio: matches!((audio, first_audio), (Some(a), Some(f)) if a.index != f.index),
    };
    let subtitle = match req.subtitle_stream_index {
        Some(i) if i >= 0 => info
            .streams
            .iter()
            .find(|s| s.kind == "Subtitle" && s.index == i),
        _ => None,
    };

    // ---- Direct play ----
    let mut reasons = Vec::new();
    let mut bitrate_ok = true;
    if info.bitrate.is_some_and(|b| b > max_bitrate) {
        bitrate_ok = false;
        reasons.push(TranscodeReason::ContainerBitrateExceedsLimit);
    }
    if video.is_none() {
        reasons.push(TranscodeReason::UnknownVideoStreamInfo);
    }
    let user_height = req.max_height.filter(|h| *h > 0);
    if let (Some(cap), Some(h)) = (user_height, video.and_then(|v| v.height))
        && h > cap
    {
        reasons.push(TranscodeReason::VideoResolutionNotSupported);
    }
    let dp_profiles: Vec<_> = p
        .direct_play_profiles
        .iter()
        .filter(|d| d.kind.eq_ignore_ascii_case("Video"))
        .collect();
    if !dp_profiles
        .iter()
        .any(|d| container_allows(&d.container, container))
    {
        reasons.push(TranscodeReason::ContainerNotSupported);
    } else {
        let in_container: Vec<_> = dp_profiles
            .iter()
            .filter(|d| container_allows(&d.container, container))
            .collect();
        if !in_container
            .iter()
            .any(|d| list_allows(&d.video_codec, video_codec.as_deref()))
        {
            reasons.push(TranscodeReason::VideoCodecNotSupported);
        }
        if audio.is_some()
            && !in_container.iter().any(|d| {
                list_allows(&d.video_codec, video_codec.as_deref())
                    && list_allows(&d.audio_codec, audio_codec.as_deref())
            })
        {
            reasons.push(TranscodeReason::AudioCodecNotSupported);
        }
    }
    for cp in p.container_profiles.iter().filter(|c| {
        c.kind.eq_ignore_ascii_case("Video") && container_allows(&c.container, container)
    }) {
        if cp.conditions.iter().any(|c| !holds(c, &subject)) {
            reasons.push(TranscodeReason::ContainerNotSupported);
        }
    }
    check_codec_profiles(
        video_profiles(p, video_codec.as_deref(), container),
        &subject,
        true,
        &mut reasons,
    );
    if audio.is_some() {
        check_codec_profiles(
            codec_profiles(p, "VideoAudio", audio_codec.as_deref(), container),
            &subject,
            false,
            &mut reasons,
        );
    }
    let dp_sub = subtitle.map(|s| subtitle_delivery(p, s, container, false));
    if let Some(None) = dp_sub {
        reasons.push(TranscodeReason::SubtitleCodecNotSupported);
    }
    reasons.sort();
    reasons.dedup();

    if req.enable_direct_play && reasons.is_empty() {
        return Decision {
            method: PlayMethod::DirectPlay,
            reasons,
            target: None,
            subtitle: dp_sub.flatten(),
        };
    }

    // ---- Direct stream or transcode ----
    let tp = transcoding_profile(p);
    let tp_video = tp.map_or("h264", |t| t.video_codec.as_str());
    let mut tp_audio = tp.map_or("aac", |t| t.audio_codec.as_str());
    let mut container_out = match tp.map(|t| t.container.to_ascii_lowercase()) {
        Some(c) if c == "mp4" || c == "fmp4" => SegmentContainer::Mp4,
        _ => SegmentContainer::Ts,
    };

    let sub_tc = subtitle.map(|s| {
        if req.always_burn_in_when_transcoding {
            None
        } else {
            subtitle_delivery(p, s, container, true)
        }
    });
    let burn = matches!(sub_tc, Some(None));
    let burn_subtitle_index = if burn {
        subtitle.map(|s| s.index)
    } else {
        None
    };

    // Video: copy when nothing about the video stream itself is the
    // problem and the transcoding profile takes the codec.
    let video_reason = reasons.iter().any(|r| r.is_video());
    let copy_codec_ok = list_allows(tp_video, video_codec.as_deref())
        && video_codec.as_deref().is_some_and(|c| {
            // HEVC and AV1 only travel in fMP4 segments. Copied HEVC
            // has B-frames, which fMP4 can only line up through an edit
            // list: players that ignore those get an encode instead.
            c == "h264"
                || (container_out == SegmentContainer::Mp4
                    && !(c == "hevc" && req.ignores_edit_lists))
        });
    let can_copy_video = req.enable_direct_stream
        && req.allow_video_stream_copy
        && video.is_some()
        && !video_reason
        && bitrate_ok
        && !burn
        && copy_codec_ok
        && !video.is_some_and(|v| v.is_interlaced);

    // Copied H.264 goes in TS segments when the client takes them: its
    // B-frames need an edit list in fMP4, which MSE players may ignore
    // (the picture then runs behind the sound); TS carries the real
    // timestamps.
    if can_copy_video
        && video_codec.as_deref() == Some("h264")
        && container_out == SegmentContainer::Mp4
        && let Some(ts) = p.transcoding_profiles.iter().find(|t| {
            t.kind.eq_ignore_ascii_case("Video")
                && t.protocol.eq_ignore_ascii_case("hls")
                && t.container.eq_ignore_ascii_case("ts")
                && list_allows(&t.video_codec, Some("h264"))
        })
    {
        container_out = SegmentContainer::Ts;
        tp_audio = ts.audio_codec.as_str();
    }
    let video_target = if can_copy_video {
        VideoTarget::Copy
    } else {
        let source_hdr = video.and_then(|v| v.video_range_type.as_deref());
        let codec = pick_video_codec(p, tp_video, source_hdr, container, encoders);
        if codec != VideoCodec::H264 {
            container_out = SegmentContainer::Mp4;
        }
        let hdr = if !is_hdr(source_hdr) {
            HdrHandling::Sdr
        } else if hdr_kept(p, codec, source_hdr, encoders) {
            HdrHandling::Keep
        } else {
            HdrHandling::Tonemap
        };
        let (max_width, max_height) = size_limits(p, codec);
        let max_height = match (max_height, user_height) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        VideoTarget::Encode {
            codec,
            hdr,
            max_width,
            max_height,
        }
    };

    let audio_target = audio.map(|a| {
        let max_ch = [
            tp.and_then(|t| t.max_audio_channels).map(|c| c as i32),
            req.max_audio_channels,
        ]
        .into_iter()
        .flatten()
        .min();
        let channels = a.channels.unwrap_or(2);
        let codec_ok = list_allows(tp_audio, audio_codec.as_deref())
            && AudioCodec::parse(audio_codec.as_deref().unwrap_or(""))
                .is_some_and(|c| c.fits(container_out));
        let channels_ok = max_ch.is_none_or(|m| channels <= m);
        let mut audio_reasons = Vec::new();
        check_codec_profiles(
            codec_profiles(p, "VideoAudio", audio_codec.as_deref(), None),
            &subject,
            false,
            &mut audio_reasons,
        );
        let low = max_bitrate <= LOW_BANDWIDTH;
        // On a thin connection a 640 kbps surround track would starve the
        // picture: re-encode anything that takes over a fifth.
        let copy_fits = !low || a.bit_rate.is_some_and(|b| b <= max_bitrate / 5);
        if req.allow_audio_stream_copy
            && codec_ok
            && channels_ok
            && audio_reasons.is_empty()
            && copy_fits
        {
            AudioTarget::Copy
        } else {
            let usable = tp_audio
                .split(',')
                .filter_map(AudioCodec::parse)
                .filter(|c| c.fits(container_out));
            let first = usable.clone().next();
            // Opus holds up far better than AAC at low rates; lossless
            // can't be squeezed, so it's passed over.
            let codec = if low {
                let lossy: Vec<AudioCodec> = usable.filter(|c| *c != AudioCodec::Flac).collect();
                lossy
                    .iter()
                    .copied()
                    .find(|c| *c == AudioCodec::Opus)
                    .or_else(|| lossy.first().copied())
                    .or(Some(AudioCodec::Aac))
            } else {
                first
            }
            .unwrap_or(AudioCodec::Aac);
            let mut ch = channels
                .min(max_ch.unwrap_or(i32::MAX))
                .min(codec.max_channels())
                .max(1);
            let bitrate = if low {
                ch = ch.min(2);
                Some(low_audio_bitrate(codec, max_bitrate))
            } else {
                codec.bitrate(ch)
            };
            AudioTarget::Encode {
                codec,
                channels: ch,
                bitrate,
            }
        }
    });

    let method = if !req.enable_transcoding && !matches!(video_target, VideoTarget::Copy) {
        // Nothing else allowed: let the client try the file anyway.
        return Decision {
            method: PlayMethod::DirectPlay,
            reasons,
            target: None,
            subtitle: dp_sub.flatten(),
        };
    } else if matches!(video_target, VideoTarget::Copy) {
        PlayMethod::DirectStream
    } else {
        PlayMethod::Transcode
    };

    Decision {
        method,
        reasons,
        target: Some(Target {
            container: container_out,
            video: video_target,
            audio: audio_target,
            audio_stream_index: audio.map(|a| a.index),
            burn_subtitle_index,
            max_bitrate,
        }),
        subtitle: if burn {
            Some(SubtitleDelivery::Encode)
        } else {
            sub_tc.flatten()
        },
    }
}

/// The output codec: keep HDR in HEVC/AV1 when the client shows it can
/// take it; otherwise the client's first choice that we can encode.
fn pick_video_codec(
    p: &DeviceProfile,
    tp_video: &str,
    source_range: Option<&str>,
    container: Option<&str>,
    enc: EncoderSupport,
) -> VideoCodec {
    let client: Vec<VideoCodec> = tp_video.split(',').filter_map(VideoCodec::parse).collect();
    let wanted = enc.order(&client);
    if is_hdr(source_range) {
        for c in &wanted {
            if *c != VideoCodec::H264 && hdr_kept(p, *c, source_range, enc) {
                return *c;
            }
        }
    }
    let _ = container;
    wanted.first().copied().unwrap_or(VideoCodec::H264)
}

/// Does the client's codec profile for `codec` accept this HDR type?
fn hdr_kept(
    p: &DeviceProfile,
    codec: VideoCodec,
    source_range: Option<&str>,
    enc: EncoderSupport,
) -> bool {
    if !enc.ten_bit_for(codec) {
        return false;
    }
    // What a Dolby Vision file falls back to when we re-encode it.
    let range = match source_range.unwrap_or("SDR") {
        "DOVIWithHDR10" | "HDR10Plus" | "DOVIWithHDR10Plus" => "HDR10",
        "DOVIWithHLG" => "HLG",
        // Profile 5 and DV-with-SDR have no HDR10 layer to keep.
        "DOVI" | "DOVIWithSDR" => return false,
        other => other,
    };
    let mut saw_range_condition = false;
    for cp in video_profiles(p, Some(codec.name()), None) {
        for c in &cp.conditions {
            if c.property == "VideoRangeType" {
                saw_range_condition = true;
                let ok = c
                    .value
                    .split('|')
                    .any(|v| v.trim().eq_ignore_ascii_case(range));
                if !ok {
                    return false;
                }
            }
        }
    }
    // Clients that care say which ranges they take; silence means SDR.
    saw_range_condition
}

/// `Width`/`Height` limits in the client's codec profile for `codec`.
fn size_limits(p: &DeviceProfile, codec: VideoCodec) -> (Option<i32>, Option<i32>) {
    let mut w = None;
    let mut h = None;
    for cp in video_profiles(p, Some(codec.name()), None) {
        for c in &cp.conditions {
            if c.condition != "LessThanEqual" {
                continue;
            }
            let Ok(v) = c.value.trim().parse::<i32>() else {
                continue;
            };
            match c.property.as_str() {
                "Width" => w = Some(w.map_or(v, |x: i32| x.min(v))),
                "Height" => h = Some(h.map_or(v, |x: i32| x.min(v))),
                _ => {}
            }
        }
    }
    (w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn web_profile() -> DeviceProfile {
        serde_json::from_str(
            r#"{
              "DirectPlayProfiles": [
                {"Container":"mp4,m4v","Type":"Video","VideoCodec":"h264,hevc,av1","AudioCodec":"aac,mp3,opus,flac"},
                {"Container":"webm","Type":"Video","VideoCodec":"vp9,av1","AudioCodec":"opus"}
              ],
              "TranscodingProfiles": [
                {"Container":"ts","Type":"Video","AudioCodec":"aac,mp3","VideoCodec":"h264",
                 "Context":"Streaming","Protocol":"hls","MaxAudioChannels":"2"}
              ],
              "CodecProfiles": [
                {"Type":"Video","Codec":"h264","Conditions":[
                  {"Condition":"LessThanEqual","Property":"VideoLevel","Value":"52"},
                  {"Condition":"EqualsAny","Property":"VideoRangeType","Value":"SDR"}
                ]},
                {"Type":"Video","Codec":"hevc","Conditions":[
                  {"Condition":"EqualsAny","Property":"VideoRangeType","Value":"SDR|HDR10|HLG"}
                ]}
              ],
              "SubtitleProfiles": [
                {"Format":"vtt","Method":"External"},
                {"Format":"ass","Method":"External"}
              ]
            }"#,
        )
        .unwrap()
    }

    fn stream(kind: &str, index: i32, codec: &str) -> MediaStream {
        MediaStream {
            kind: kind.into(),
            index,
            codec: Some(codec.into()),
            ..MediaStream::default()
        }
    }

    fn movie(container: &str, video: &str, audio: &str) -> MediaInfo {
        let mut v = stream("Video", 0, video);
        v.width = Some(1920);
        v.height = Some(1080);
        v.level = Some(41.0);
        let mut a = stream("Audio", 1, audio);
        a.channels = Some(6);
        a.is_default = true;
        MediaInfo {
            container: Some(container.into()),
            bitrate: Some(10_000_000),
            run_time_ticks: Some(60 * 60 * 10_000_000),
            streams: vec![v, a],
            ..MediaInfo::default()
        }
    }

    #[test]
    fn thin_connections_get_av1_and_low_rate_opus() {
        let mut p = web_profile();
        p.transcoding_profiles[0].container = "mp4".into();
        p.transcoding_profiles[0].video_codec = "av1,hevc,h264".into();
        p.transcoding_profiles[0].audio_codec = "aac,opus".into();
        p.transcoding_profiles[0].max_audio_channels = Some(6);
        let arc = EncoderSupport {
            hevc: true,
            av1: true,
            ten_bit: true,
            av1_ten_bit: true,
            prefer_av1: true,
        };
        let mut info = movie("mkv", "h264", "eac3");
        info.streams[1].bit_rate = Some(640_000);
        let at_with = |p: &DeviceProfile, bitrate: i64| {
            let req = PlaybackRequest {
                max_streaming_bitrate: Some(bitrate),
                ..PlaybackRequest::default()
            };
            decide(&info, p, &req, arc).target.unwrap()
        };
        let at = |bitrate: i64| at_with(&p, bitrate);
        let t = at(720_000);
        assert!(matches!(
            t.video,
            VideoTarget::Encode {
                codec: VideoCodec::Av1,
                ..
            }
        ));
        assert_eq!(
            t.audio,
            Some(AudioTarget::Encode {
                codec: AudioCodec::Opus,
                channels: 2,
                bitrate: Some(48_000)
            })
        );
        let t = at(1_500_000);
        assert_eq!(
            t.audio,
            Some(AudioTarget::Encode {
                codec: AudioCodec::Opus,
                channels: 2,
                bitrate: Some(96_000)
            })
        );
        // A normal connection keeps the surround track as it was.
        let t = at(20_000_000);
        assert!(matches!(
            t.audio,
            Some(AudioTarget::Encode {
                codec: AudioCodec::Aac,
                channels: 6,
                ..
            }) | Some(AudioTarget::Copy)
        ));
        // FLAC is never picked for a thin connection.
        let mut flac = p.clone();
        flac.transcoding_profiles[0].audio_codec = "flac,aac".into();
        assert!(matches!(
            at_with(&flac, 720_000).audio,
            Some(AudioTarget::Encode {
                codec: AudioCodec::Aac,
                ..
            })
        ));
        // A client without Opus gets stereo AAC at a low rate.
        let mut p = p.clone();
        p.transcoding_profiles[0].audio_codec = "aac".into();
        assert_eq!(
            at_with(&p, 720_000).audio,
            Some(AudioTarget::Encode {
                codec: AudioCodec::Aac,
                channels: 2,
                bitrate: Some(96_000)
            })
        );
    }

    #[test]
    fn mp4_h264_aac_direct_plays() {
        let d = decide(
            &movie("mp4", "h264", "aac"),
            &web_profile(),
            &PlaybackRequest::default(),
            EncoderSupport::CPU,
        );
        assert_eq!(d.method, PlayMethod::DirectPlay);
        assert!(d.reasons.is_empty());
    }

    #[test]
    fn av1_sources_play_without_a_video_encode() {
        let d = decide(
            &movie("mp4", "av1", "opus"),
            &web_profile(),
            &PlaybackRequest::default(),
            EncoderSupport::CPU,
        );
        assert_eq!(d.method, PlayMethod::DirectPlay);
        assert!(d.reasons.is_empty());
        // In MKV, a client with fMP4 HLS for AV1 gets the video copied.
        let mut p = web_profile();
        p.transcoding_profiles[0].container = "mp4".into();
        p.transcoding_profiles[0].video_codec = "av1,hevc,h264".into();
        p.transcoding_profiles[0].audio_codec = "aac,opus".into();
        let d = decide(
            &movie("mkv", "av1", "opus"),
            &p,
            &PlaybackRequest::default(),
            EncoderSupport::CPU,
        );
        assert_eq!(d.method, PlayMethod::DirectStream, "{:?}", d.reasons);
        assert_eq!(d.target.unwrap().video, VideoTarget::Copy);
    }

    #[test]
    fn the_users_resolution_cap_applies() {
        let req = PlaybackRequest {
            max_height: Some(720),
            ..PlaybackRequest::default()
        };
        // Would direct play, but is taller than the user allows.
        let d = decide(
            &movie("mp4", "h264", "aac"),
            &web_profile(),
            &req,
            EncoderSupport::CPU,
        );
        assert_eq!(d.method, PlayMethod::Transcode);
        assert_eq!(
            d.reasons,
            vec![TranscodeReason::VideoResolutionNotSupported]
        );
        let VideoTarget::Encode { max_height, .. } = d.target.unwrap().video else {
            panic!("expected an encode");
        };
        assert_eq!(max_height, Some(720));
        // At or under the cap: untouched.
        let req = PlaybackRequest {
            max_height: Some(1080),
            ..req
        };
        let d = decide(
            &movie("mp4", "h264", "aac"),
            &web_profile(),
            &req,
            EncoderSupport::CPU,
        );
        assert_eq!(d.method, PlayMethod::DirectPlay);
    }

    #[test]
    fn copies_avoid_fmp4_edit_lists() {
        // Jellyfin Web on Firefox: fMP4 first, then TS.
        let p: DeviceProfile = serde_json::from_str(
            r#"{"TranscodingProfiles":[
                {"Container":"mp4","Type":"Video","Protocol":"hls","VideoCodec":"av1,hevc,h264","AudioCodec":"aac,opus,flac"},
                {"Container":"ts","Type":"Video","Protocol":"hls","VideoCodec":"h264","AudioCodec":"aac,mp3"}]}"#,
        )
        .unwrap();
        let mut req = PlaybackRequest {
            ignores_edit_lists: true,
            ..PlaybackRequest::default()
        };
        let gpu = EncoderSupport {
            hevc: true,
            av1: true,
            ten_bit: true,
            av1_ten_bit: true,
            prefer_av1: false,
        };
        // H.264 is copied into TS, its audio made to fit.
        let t = decide(&movie("mkv", "h264", "flac"), &p, &req, gpu)
            .target
            .unwrap();
        assert_eq!(
            (t.video, t.container),
            (VideoTarget::Copy, SegmentContainer::Ts)
        );
        assert!(matches!(
            t.audio,
            Some(AudioTarget::Encode {
                codec: AudioCodec::Aac,
                ..
            })
        ));
        // HEVC is encoded for a player that ignores edit lists...
        let t = decide(&movie("mkv", "hevc", "aac"), &p, &req, gpu)
            .target
            .unwrap();
        assert!(matches!(t.video, VideoTarget::Encode { .. }));
        // ...and copied into fMP4 for the others.
        req.ignores_edit_lists = false;
        let t = decide(&movie("mkv", "hevc", "aac"), &p, &req, gpu)
            .target
            .unwrap();
        assert_eq!(
            (t.video, t.container),
            (VideoTarget::Copy, SegmentContainer::Mp4)
        );
    }

    #[test]
    fn mkv_with_ac3_remuxes_and_transcodes_only_audio() {
        let d = decide(
            &movie("mkv", "h264", "ac3"),
            &web_profile(),
            &PlaybackRequest::default(),
            EncoderSupport::CPU,
        );
        assert_eq!(d.method, PlayMethod::DirectStream);
        assert_eq!(d.reasons, vec![TranscodeReason::ContainerNotSupported]);
        let t = d.target.unwrap();
        assert_eq!(t.video, VideoTarget::Copy);
        assert_eq!(
            t.audio,
            Some(AudioTarget::Encode {
                codec: AudioCodec::Aac,
                channels: 2,
                bitrate: Some(192_000)
            })
        );
    }

    #[test]
    fn over_the_bitrate_cap_transcodes() {
        let req = PlaybackRequest {
            max_streaming_bitrate: Some(4_000_000),
            ..PlaybackRequest::default()
        };
        let d = decide(
            &movie("mp4", "h264", "aac"),
            &web_profile(),
            &req,
            EncoderSupport::CPU,
        );
        assert_eq!(d.method, PlayMethod::Transcode);
        assert_eq!(
            d.reasons,
            vec![TranscodeReason::ContainerBitrateExceedsLimit]
        );
        assert_eq!(d.target.unwrap().max_bitrate, 4_000_000);
    }

    #[test]
    fn hdr_hevc_is_kept_when_the_client_takes_hdr_hevc() {
        let mut info = movie("mkv", "hevc", "eac3");
        info.streams[0].video_range_type = Some("HDR10".into());
        info.streams[0].bit_depth = Some(10);
        let mut p = web_profile();
        p.transcoding_profiles[0].video_codec = "h264,hevc".into();
        let gpu = EncoderSupport {
            hevc: true,
            av1: true,
            ten_bit: true,
            av1_ten_bit: true,
            prefer_av1: false,
        };
        let req = PlaybackRequest {
            max_streaming_bitrate: Some(8_000_000),
            ..PlaybackRequest::default()
        };
        let d = decide(&info, &p, &req, gpu);
        let t = d.target.unwrap();
        assert_eq!(t.container, SegmentContainer::Mp4);
        assert!(matches!(
            t.video,
            VideoTarget::Encode {
                codec: VideoCodec::Hevc,
                hdr: HdrHandling::Keep,
                ..
            }
        ));
        // Without HEVC encoding, H.264 with tone mapping.
        let d = decide(&info, &p, &req, EncoderSupport::CPU);
        assert!(matches!(
            d.target.unwrap().video,
            VideoTarget::Encode {
                codec: VideoCodec::H264,
                hdr: HdrHandling::Tonemap,
                ..
            }
        ));
    }

    #[test]
    fn av1_preferred_when_the_client_takes_it() {
        let info = movie("mkv", "mpeg2video", "aac");
        let mut p = web_profile();
        p.transcoding_profiles[0].video_codec = "h264,hevc,av1".into();
        let mut gpu = EncoderSupport {
            hevc: true,
            av1: true,
            ten_bit: true,
            av1_ten_bit: true,
            prefer_av1: true,
        };
        let req = PlaybackRequest::default();
        let codec = |d: Decision| match d.target.unwrap().video {
            VideoTarget::Encode { codec, .. } => codec,
            VideoTarget::Copy => panic!("copied"),
        };
        let d = decide(&info, &p, &req, gpu);
        assert_eq!(d.target.as_ref().unwrap().container, SegmentContainer::Mp4);
        assert_eq!(codec(d), VideoCodec::Av1);
        // Not offered by the client: HEVC next.
        let mut no_av1 = p.clone();
        no_av1.transcoding_profiles[0].video_codec = "h264,hevc".into();
        assert_eq!(codec(decide(&info, &no_av1, &req, gpu)), VideoCodec::Hevc);
        // Preference off: the client's order.
        gpu.prefer_av1 = false;
        assert_eq!(codec(decide(&info, &p, &req, gpu)), VideoCodec::H264);
        // No AV1 encoder: never AV1.
        gpu.prefer_av1 = true;
        gpu.av1 = false;
        assert_eq!(codec(decide(&info, &p, &req, gpu)), VideoCodec::Hevc);

        // HDR the client keeps only in HEVC: kept in HEVC, not tone
        // mapped into AV1.
        let mut hdr = movie("mkv", "mpeg2video", "aac");
        hdr.streams[0].video_range_type = Some("HDR10".into());
        gpu.av1 = true;
        let d = decide(&hdr, &p, &req, gpu);
        assert!(matches!(
            d.target.unwrap().video,
            VideoTarget::Encode {
                codec: VideoCodec::Hevc,
                hdr: HdrHandling::Keep,
                ..
            }
        ));
    }

    #[test]
    fn bitmap_subtitles_burn_in() {
        let mut info = movie("mp4", "h264", "aac");
        let mut pgs = stream("Subtitle", 2, "hdmv_pgs_subtitle");
        pgs.is_text_subtitle_stream = false;
        info.streams.push(pgs);
        let mut srt = stream("Subtitle", 3, "subrip");
        srt.is_text_subtitle_stream = true;
        srt.supports_external_stream = true;
        info.streams.push(srt);

        let req = PlaybackRequest {
            subtitle_stream_index: Some(2),
            ..PlaybackRequest::default()
        };
        let d = decide(&info, &web_profile(), &req, EncoderSupport::CPU);
        assert_eq!(d.method, PlayMethod::Transcode);
        assert_eq!(d.subtitle, Some(SubtitleDelivery::Encode));
        assert_eq!(d.target.unwrap().burn_subtitle_index, Some(2));

        let req = PlaybackRequest {
            subtitle_stream_index: Some(3),
            ..PlaybackRequest::default()
        };
        let d = decide(&info, &web_profile(), &req, EncoderSupport::CPU);
        assert_eq!(d.method, PlayMethod::DirectPlay);
        assert_eq!(d.subtitle, Some(SubtitleDelivery::External));

        // ASS without an ASS profile: burned in, not flattened to text.
        let mut ass = stream("Subtitle", 4, "ass");
        ass.is_text_subtitle_stream = true;
        ass.supports_external_stream = true;
        info.streams.push(ass);
        let mut p = web_profile();
        p.subtitle_profiles.retain(|sp| sp.format != "ass");
        let req = PlaybackRequest {
            subtitle_stream_index: Some(4),
            ..PlaybackRequest::default()
        };
        let d = decide(&info, &p, &req, EncoderSupport::CPU);
        assert_eq!(d.subtitle, Some(SubtitleDelivery::Encode));
    }

    #[test]
    fn interlaced_video_is_not_copied() {
        let mut info = movie("mkv", "h264", "aac");
        info.streams[0].is_interlaced = true;
        let d = decide(
            &info,
            &web_profile(),
            &PlaybackRequest::default(),
            EncoderSupport::CPU,
        );
        assert_eq!(d.method, PlayMethod::Transcode);
    }
}
