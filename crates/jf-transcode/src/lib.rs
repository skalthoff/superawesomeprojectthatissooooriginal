//! Video transcoding for jellyfin-rs.
//!
//! - [`decision`]: direct play, remux or transcode, from the client's
//!   `DeviceProfile` (upstream's `StreamBuilder`).
//! - [`ladder`]: the quality levels offered to adaptive players.
//! - [`segments`]: the fixed segment grid and HLS playlists.
//! - [`command`]: ffmpeg command lines, GPU (Intel QSV/VA-API) or CPU.
//! - [`hw`]: what the GPU can do, found by trying it.
//! - [`manager`]: running encodes, seek-restarts and the segment cache.

pub mod audio;
pub mod avsync;
pub mod cache;
pub mod command;
pub mod conditions;
pub mod copies;
pub mod decision;
pub mod hw;
pub mod keyframes;
pub mod ladder;
pub mod manager;
pub mod plan;
pub mod profile;
pub mod reason;
pub mod remux;
pub mod segments;
pub mod selftest;
pub mod types;

pub use decision::{Decision, EncoderSupport, PlayMethod, PlaybackRequest, decide};
pub use hw::{Hardware, detect};
pub use manager::{Stream, TranscodeError, Transcoder};
pub use profile::DeviceProfile;
