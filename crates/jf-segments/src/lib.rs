//! Media segments: finding intros, credits, recaps and previews so clients
//! can offer "Skip intro", replacing the Intro Skipper plugin.
//!
//! Two sources, cheapest first:
//! 1. **Chapters** named like `Intro`, `Opening`, `Recap`, `Credits`.
//! 2. **Audio fingerprints**: episodes of a season share their theme
//!    music. Each episode's opening (and closing) minutes are fingerprinted
//!    with ffmpeg's chromaprint muxer and compared with the other episodes;
//!    the longest stretch of matching audio is the intro (or credits).
//!
//! Everything here runs ffmpeg on the CPU at low priority, never on the
//! GPU, so it doesn't compete with playback.

pub mod analyze;
pub mod chapters;
pub mod compare;
pub mod detector;
pub mod fingerprint;
#[doc(hidden)]
pub mod test_audio;

/// .NET ticks per second.
pub const TICKS_PER_SECOND: i64 = 10_000_000;

/// Upstream's `MediaSegmentType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SegmentKind {
    Unknown,
    Commercial,
    Preview,
    Recap,
    Outro,
    Intro,
}

impl SegmentKind {
    /// The name clients use.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Commercial => "Commercial",
            Self::Preview => "Preview",
            Self::Recap => "Recap",
            Self::Outro => "Outro",
            Self::Intro => "Intro",
        }
    }

    /// Parse a client's or the database's name (case-insensitive), or
    /// upstream's numeric value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "unknown" | "0" => Self::Unknown,
            "commercial" | "1" => Self::Commercial,
            "preview" | "2" => Self::Preview,
            "recap" | "3" => Self::Recap,
            "outro" | "credits" | "4" => Self::Outro,
            "intro" | "introduction" | "5" => Self::Intro,
            _ => return None,
        })
    }
}

/// A found segment, in ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub kind: SegmentKind,
    pub start: i64,
    pub end: i64,
}

/// Seconds to ticks.
#[must_use]
#[allow(clippy::cast_possible_truncation, reason = "media positions")]
pub fn ticks(seconds: f64) -> i64 {
    (seconds * TICKS_PER_SECOND as f64).round() as i64
}

/// Ticks to seconds.
#[must_use]
#[allow(clippy::cast_precision_loss, reason = "media positions")]
pub fn seconds(ticks: i64) -> f64 {
    ticks as f64 / TICKS_PER_SECOND as f64
}
