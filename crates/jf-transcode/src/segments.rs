//! The segment grid and the HLS playlists built on it.
//!
//! Segment `n` always covers source time `[n·L, (n+1)·L)`, where `L` is a
//! whole number of frames close to the configured length. Because the grid
//! depends only on the file, an encode started at any segment (a seek), at
//! any quality level, cuts at the same frames. That is what lets a seek
//! start a new encode instead of restarting from zero, lets segments from
//! earlier encodes be reused, and lets players switch levels anywhere.

use std::fmt::Write as _;

use crate::ladder::Level;
use crate::types::{AudioCodec, HdrHandling, SegmentContainer, VideoCodec};

/// The constant added to every output timestamp, in seconds.
///
/// MPEG-TS needs room before zero for B-frame reordering; without a fixed
/// base an encode that starts at zero is shifted by the encoder delay and
/// one started later is not, so their segments would not line up. Ten
/// seconds also matches upstream's WebVTT `X-TIMESTAMP-MAP=MPEGTS:900000`,
/// so subtitle playlists stay in sync.
pub const TIMESTAMP_BASE: f64 = 10.0;

/// A file's segment grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    /// Segment length in seconds (a whole number of frames when the frame
    /// rate is known).
    pub segment: f64,
    /// Frames per segment, when the frame rate is known.
    pub frames: Option<u32>,
    /// File duration in seconds.
    pub duration: f64,
}

/// A frame rate as a fraction, recovering NTSC rates from their rounded
/// decimal form (23.976 → 24000/1001).
#[must_use]
pub fn frame_rate_fraction(fps: f64) -> Option<(u64, u64)> {
    if !(fps.is_finite() && fps > 1.0 && fps < 1000.0) {
        return None;
    }
    let ntsc = fps * 1.001;
    if (fps - fps.round()).abs() > 0.005 && (ntsc - ntsc.round()).abs() < 0.01 {
        return Some((ntsc.round() as u64 * 1000, 1001));
    }
    if (fps - fps.round()).abs() < 0.005 {
        return Some((fps.round() as u64, 1));
    }
    Some(((fps * 1000.0).round() as u64, 1000))
}

impl Layout {
    /// The grid for a file of `duration` seconds at `fps`, with segments
    /// as close to `target` seconds as whole frames allow.
    #[must_use]
    pub fn new(duration: f64, fps: Option<f64>, target: f64) -> Self {
        let target = target.clamp(1.0, 10.0);
        match fps.and_then(frame_rate_fraction) {
            Some((num, den)) => {
                let fps = num as f64 / den as f64;
                let frames = (target * fps).round().max(1.0) as u32;
                Self {
                    segment: f64::from(frames) * den as f64 / num as f64,
                    frames: Some(frames),
                    duration,
                }
            }
            None => Self {
                segment: target,
                frames: None,
                duration,
            },
        }
    }

    /// Number of segments.
    #[must_use]
    pub fn count(&self) -> u32 {
        // A sliver under a millisecond at the end is not worth a segment.
        (((self.duration - 0.001) / self.segment).ceil().max(1.0)) as u32
    }

    /// Start of segment `n`, in source seconds.
    #[must_use]
    pub fn start(&self, n: u32) -> f64 {
        f64::from(n) * self.segment
    }

    /// Length of segment `n`.
    #[must_use]
    pub fn length(&self, n: u32) -> f64 {
        if n + 1 >= self.count() {
            (self.duration - self.start(n)).max(0.001)
        } else {
            self.segment
        }
    }

    /// The segment holding source time `t`.
    #[must_use]
    pub fn index_at(&self, t: f64) -> u32 {
        ((t.max(0.0) / self.segment).floor() as u32).min(self.count() - 1)
    }
}

/// A seconds value as ffmpeg takes it.
#[must_use]
pub fn secs(t: f64) -> String {
    format!("{t:.6}")
}

/// The media playlist for one level. `segment_uri(n)` names segment `n`;
/// `init_uri` is the fMP4 header.
#[must_use]
pub fn media_playlist(
    layout: &Layout,
    container: SegmentContainer,
    init_uri: Option<&str>,
    segment_uri: impl Fn(u32) -> String,
) -> String {
    let mut s = String::with_capacity(64 * layout.count() as usize + 256);
    // A segment can run up to a frame past the grid.
    let target = (layout.segment + 0.5).ceil() as u32;
    let version = if container == SegmentContainer::Mp4 {
        7
    } else {
        3
    };
    let _ = write!(
        s,
        "#EXTM3U\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-VERSION:{version}\n\
         #EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-INDEPENDENT-SEGMENTS\n"
    );
    if let (SegmentContainer::Mp4, Some(init)) = (container, init_uri) {
        let _ = writeln!(s, "#EXT-X-MAP:URI=\"{init}\"");
    }
    for n in 0..layout.count() {
        let _ = writeln!(
            s,
            "#EXTINF:{:.6}, nodesc\n{}",
            layout.length(n),
            segment_uri(n)
        );
    }
    s.push_str("#EXT-X-ENDLIST\n");
    s
}

/// One entry of the master playlist.
#[derive(Debug, Clone)]
pub struct Variant {
    pub uri: String,
    /// Peak bitrate including audio.
    pub bandwidth: i64,
    pub average_bandwidth: Option<i64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub frame_rate: Option<f64>,
    /// RFC 6381 codec string, e.g. `avc1.640028,mp4a.40.2`.
    pub codecs: Option<String>,
    /// `SDR`, `PQ` or `HLG`.
    pub video_range: Option<&'static str>,
}

/// A subtitle rendition in the master playlist.
#[derive(Debug, Clone)]
pub struct SubtitleRendition {
    pub name: String,
    pub language: Option<String>,
    pub default: bool,
    pub forced: bool,
    pub uri: String,
}

/// The master playlist listing every level.
#[must_use]
pub fn master_playlist(variants: &[Variant], subtitles: &[SubtitleRendition]) -> String {
    let mut s = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    for sub in subtitles {
        let _ = write!(
            s,
            "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"{}\",DEFAULT={},FORCED={},AUTOSELECT=YES",
            sub.name.replace('"', "'"),
            if sub.default { "YES" } else { "NO" },
            if sub.forced { "YES" } else { "NO" },
        );
        if let Some(l) = &sub.language {
            let _ = write!(s, ",LANGUAGE=\"{}\"", l.replace('"', ""));
        }
        let _ = writeln!(s, ",URI=\"{}\"", sub.uri);
    }
    for v in variants {
        let _ = write!(s, "#EXT-X-STREAM-INF:BANDWIDTH={}", v.bandwidth);
        if let Some(a) = v.average_bandwidth {
            let _ = write!(s, ",AVERAGE-BANDWIDTH={a}");
        }
        if let Some(r) = v.video_range {
            let _ = write!(s, ",VIDEO-RANGE={r}");
        }
        if let Some(c) = &v.codecs {
            let _ = write!(s, ",CODECS=\"{c}\"");
        }
        if let (Some(w), Some(h)) = (v.width, v.height) {
            let _ = write!(s, ",RESOLUTION={w}x{h}");
        }
        if let Some(f) = v.frame_rate {
            let _ = write!(s, ",FRAME-RATE={f:.3}");
        }
        if !subtitles.is_empty() {
            s.push_str(",SUBTITLES=\"subs\"");
        }
        let _ = writeln!(s, "\n{}", v.uri);
    }
    s
}

/// The RFC 6381 string for an encoded level.
#[must_use]
pub fn video_codec_string(codec: VideoCodec, level: &Level, fps: f64, hdr: HdrHandling) -> String {
    let pixels = i64::from(level.width) * i64::from(level.height);
    let fast = fps > 31.0;
    let ten_bit = hdr == HdrHandling::Keep;
    match codec {
        VideoCodec::H264 => {
            let lvl = if pixels > 2_228_224 {
                0x33 // 5.1
            } else if pixels > 983_040 || fast {
                if fast { 0x2a } else { 0x28 } // 4.2 / 4.0
            } else {
                0x1f // 3.1
            };
            format!("avc1.6400{lvl:02x}")
        }
        VideoCodec::Hevc => {
            let lvl = if pixels > 2_228_224 {
                153
            } else if pixels > 983_040 {
                123
            } else {
                93
            };
            if ten_bit {
                format!("hvc1.2.4.L{lvl}.B0")
            } else {
                format!("hvc1.1.6.L{lvl}.B0")
            }
        }
        VideoCodec::Av1 => {
            let lvl = if pixels > 2_228_224 {
                13
            } else if pixels > 983_040 {
                9
            } else {
                5
            };
            format!("av01.0.{lvl:02}M.{}", if ten_bit { "10" } else { "08" })
        }
    }
}

/// The RFC 6381 string for an audio codec.
#[must_use]
pub fn audio_codec_string(codec: &str) -> Option<&'static str> {
    Some(match AudioCodec::parse(codec)? {
        AudioCodec::Aac => "mp4a.40.2",
        AudioCodec::Mp3 => "mp4a.40.34",
        AudioCodec::Ac3 => "ac-3",
        AudioCodec::Eac3 => "ec-3",
        AudioCodec::Opus => "Opus",
        AudioCodec::Flac => "fLaC",
    })
}

/// The RFC 6381 string for a copied H.264 stream, from its probed profile
/// and level; `None` when they are unknown.
#[must_use]
pub fn source_h264_codec_string(profile: Option<&str>, level: Option<f64>) -> Option<String> {
    let idc = match profile?.to_ascii_lowercase().as_str() {
        "constrained baseline" => "42E0",
        "baseline" => "4200",
        "main" => "4D40",
        "high" => "6400",
        "high 10" => "6E00",
        _ => return None,
    };
    let level = level? as u32;
    Some(format!("avc1.{idc}{level:02X}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ntsc_rates() {
        assert_eq!(frame_rate_fraction(23.976), Some((24000, 1001)));
        assert_eq!(frame_rate_fraction(29.97), Some((30000, 1001)));
        assert_eq!(frame_rate_fraction(59.94), Some((60000, 1001)));
        assert_eq!(frame_rate_fraction(25.0), Some((25, 1)));
        assert_eq!(frame_rate_fraction(0.0), None);
    }

    #[test]
    fn grid_is_whole_frames() {
        let l = Layout::new(40.0, Some(23.976), 3.0);
        assert_eq!(l.frames, Some(72));
        assert!((l.segment - 3.003).abs() < 1e-9);
        assert_eq!(l.count(), 14);
        assert!((l.length(13) - (40.0 - 13.0 * 3.003)).abs() < 1e-9);
        assert_eq!(l.index_at(3.003), 1);
        assert_eq!(l.index_at(3.002), 0);
        assert_eq!(l.index_at(1e9), 13);

        let l = Layout::new(9.0, Some(25.0), 3.0);
        assert_eq!(l.count(), 3);
        let l = Layout::new(10.0, None, 4.0);
        assert_eq!((l.segment, l.count()), (4.0, 3));
    }

    #[test]
    fn playlists() {
        let l = Layout::new(7.0, Some(25.0), 3.0);
        let p = media_playlist(&l, SegmentContainer::Mp4, Some("init.mp4"), |n| {
            format!("{n}.mp4")
        });
        assert!(p.contains("#EXT-X-MAP:URI=\"init.mp4\""));
        assert!(p.contains("#EXT-X-TARGETDURATION:4"));
        assert!(p.contains("#EXTINF:1.000000, nodesc\n2.mp4"));
        assert!(p.ends_with("#EXT-X-ENDLIST\n"));

        let m = master_playlist(
            &[Variant {
                uri: "main.m3u8?level=0".into(),
                bandwidth: 9_200_000,
                average_bandwidth: None,
                width: Some(1920),
                height: Some(1080),
                frame_rate: Some(23.976),
                codecs: Some("avc1.640028,mp4a.40.2".into()),
                video_range: Some("SDR"),
            }],
            &[],
        );
        assert!(m.contains(
            "#EXT-X-STREAM-INF:BANDWIDTH=9200000,VIDEO-RANGE=SDR,CODECS=\"avc1.640028,mp4a.40.2\",RESOLUTION=1920x1080,FRAME-RATE=23.976\nmain.m3u8?level=0"
        ));
    }

    #[test]
    fn codec_strings() {
        let lvl = Level {
            width: 1920,
            height: 1080,
            video_bitrate: 1,
        };
        assert_eq!(
            video_codec_string(VideoCodec::H264, &lvl, 24.0, HdrHandling::Sdr),
            "avc1.640028"
        );
        assert_eq!(
            video_codec_string(VideoCodec::Hevc, &lvl, 24.0, HdrHandling::Keep),
            "hvc1.2.4.L123.B0"
        );
        assert_eq!(
            source_h264_codec_string(Some("High"), Some(41.0)).as_deref(),
            Some("avc1.640029")
        );
        assert_eq!(audio_codec_string("eac3"), Some("ec-3"));
    }
}
