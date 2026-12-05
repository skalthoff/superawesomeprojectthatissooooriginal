//! Music for jellyfin-rs: reading audio tags, naming and identifying
//! artists and genres the way Jellyfin does, rolling track facts up into
//! albums, finding lyrics, and pulling cover art out of audio files.
//!
//! Everything here is plain, blocking code over files and values; the
//! service crate decides when to run it and the database crate stores it.

pub mod album;
pub mod art;
pub mod lrclib;
pub mod lrclib_dump;
pub mod lyrics;
pub mod names;
pub mod tags;
