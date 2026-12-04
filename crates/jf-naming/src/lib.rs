//! File and folder name parsing, ported from upstream Jellyfin's
//! `Emby.Naming` so that libraries are recognised exactly as they are today.
//!
//! The regular expressions are upstream's, translated to Rust syntax (with
//! `fancy-regex` for the look-arounds and atomic groups .NET supports), and
//! the test suite replays upstream's test cases from `tests/fixtures`.

pub mod audio;
pub mod clean;
mod collate;
pub mod episode;
pub mod extensions;
pub mod season;
pub mod series;
pub mod stack;
pub mod versions;
pub mod video;
pub mod video_list;

pub(crate) fn re(pattern: &str) -> fancy_regex::Regex {
    fancy_regex::Regex::new(pattern)
        .unwrap_or_else(|e| panic!("invalid built-in pattern {pattern:?}: {e}"))
}

/// Last path component, splitting on `/` only (as .NET does on Linux).
pub(crate) fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
