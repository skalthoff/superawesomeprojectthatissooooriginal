//! Output formats.

/// Video codecs we can produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
}

impl VideoCodec {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match crate::profile::normalize_codec(s).as_str() {
            "h264" => Some(Self::H264),
            "hevc" => Some(Self::Hevc),
            "av1" => Some(Self::Av1),
            _ => None,
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
        }
    }

    /// Bits per pixel-second relative to H.264 for the same quality.
    #[must_use]
    pub fn efficiency(self) -> f64 {
        match self {
            Self::H264 => 1.0,
            Self::Hevc => 0.65,
            Self::Av1 => 0.55,
        }
    }
}

/// Audio codecs we can produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioCodec {
    Aac,
    Mp3,
    Ac3,
    Eac3,
    Opus,
    Flac,
}

impl AudioCodec {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "aac" => Some(Self::Aac),
            "mp3" => Some(Self::Mp3),
            "ac3" => Some(Self::Ac3),
            "eac3" => Some(Self::Eac3),
            "opus" => Some(Self::Opus),
            "flac" => Some(Self::Flac),
            _ => None,
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Mp3 => "mp3",
            Self::Ac3 => "ac3",
            Self::Eac3 => "eac3",
            Self::Opus => "opus",
            Self::Flac => "flac",
        }
    }

    /// The ffmpeg encoder.
    #[must_use]
    pub fn encoder(self) -> &'static str {
        match self {
            Self::Aac => "aac",
            Self::Mp3 => "libmp3lame",
            Self::Ac3 => "ac3",
            Self::Eac3 => "eac3",
            Self::Opus => "libopus",
            Self::Flac => "flac",
        }
    }

    #[must_use]
    pub fn max_channels(self) -> i32 {
        match self {
            Self::Mp3 => 2,
            Self::Aac | Self::Ac3 => 6,
            Self::Eac3 | Self::Opus | Self::Flac => 8,
        }
    }

    /// A good bitrate for `channels`; `None` for lossless.
    #[must_use]
    pub fn bitrate(self, channels: i32) -> Option<i64> {
        let ch = i64::from(channels.max(1));
        match self {
            Self::Flac => None,
            Self::Mp3 => Some(192_000),
            Self::Opus => Some((64_000 * ch).min(512_000)),
            Self::Aac => Some(if ch <= 2 { 192_000 } else { 384_000 }),
            Self::Ac3 | Self::Eac3 => Some(if ch <= 2 { 192_000 } else { 640_000 }),
        }
    }

    /// Can it go in this segment container?
    #[must_use]
    pub fn fits(self, container: SegmentContainer) -> bool {
        match container {
            SegmentContainer::Ts => {
                matches!(self, Self::Aac | Self::Mp3 | Self::Ac3 | Self::Eac3)
            }
            SegmentContainer::Mp4 => true,
        }
    }
}

/// HLS segment format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SegmentContainer {
    /// MPEG-TS: every segment stands alone.
    Ts,
    /// Fragmented MP4 with an init segment; needed for HEVC and AV1.
    Mp4,
}

impl SegmentContainer {
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Ts => "ts",
            Self::Mp4 => "mp4",
        }
    }
}

/// What happens to HDR when video is re-encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HdrHandling {
    /// The source is SDR.
    Sdr,
    /// Tone map to SDR BT.709.
    Tonemap,
    /// Keep HDR10/HLG in a 10-bit encode.
    Keep,
}

/// Is this stream HDR (anything but SDR)?
#[must_use]
pub fn is_hdr(range_type: Option<&str>) -> bool {
    range_type.is_some_and(|r| !r.eq_ignore_ascii_case("SDR") && !r.is_empty())
}
