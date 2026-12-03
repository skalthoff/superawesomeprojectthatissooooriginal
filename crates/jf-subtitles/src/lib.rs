//! Subtitles: reading and writing text formats, pulling subtitle tracks
//! and fonts out of media files, and choosing how a client gets them.
//!
//! Text conversion is done here in Rust (SRT, WebVTT, ASS/SSA in; WebVTT,
//! SRT, ASS, SSA, TTML and Jellyfin's JSON out). ffmpeg is only used to
//! read tracks out of containers and for rare text formats (SAMI, MicroDVD,
//! `mov_text`, ...), which it turns into SRT first.

pub mod delivery;
pub mod extract;
pub mod fonts;
pub mod hls;
pub mod model;
pub mod opensubtitles;
pub mod parse;
pub mod write;

pub use model::{Cue, Track};

/// Errors reading or converting subtitles.
#[derive(Debug, thiserror::Error)]
pub enum SubtitleError {
    #[error("unsupported subtitle format {0}")]
    UnsupportedFormat(String),
    #[error("could not read subtitle: {0}")]
    Io(#[from] std::io::Error),
    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),
    #[error("subtitle extraction timed out")]
    Timeout,
}

/// The canonical name of a subtitle format or codec, as used for file
/// extensions and conversions: `srt`, `vtt`, `ass`, `ssa`, `ttml`,
/// `json`, `sup`, or the input lowercased.
#[must_use]
pub fn canonical_format(format: &str) -> String {
    match format.to_ascii_lowercase().as_str() {
        "subrip" | "srt" => "srt",
        "webvtt" | "vtt" => "vtt",
        "js" | "json" => "json",
        "pgssub" | "pgs" | "sup" | "hdmv_pgs_subtitle" => "sup",
        "dfxp" | "ttml" => "ttml",
        other => return other.to_owned(),
    }
    .to_owned()
}

/// The `Content-Type` for a subtitle format.
#[must_use]
pub fn mime_type(format: &str) -> &'static str {
    match canonical_format(format).as_str() {
        "vtt" => "text/vtt; charset=utf-8",
        "srt" => "application/x-subrip; charset=utf-8",
        "ass" | "ssa" => "text/x-ssa; charset=utf-8",
        "ttml" => "application/ttml+xml; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "sup" => "application/octet-stream",
        "sub" | "idx" => "text/plain; charset=utf-8",
        _ => "text/plain; charset=utf-8",
    }
}
