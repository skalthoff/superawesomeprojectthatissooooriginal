//! Client compatibility tests for jellyfin-rs.
//!
//! Each file in `scenarios/` is the request sequence one Jellyfin client app
//! sends for one task (sign in, load home, play a movie, browse an album…).
//! The runner replays it against a server and checks every response two
//! ways: the scenario's own expectations, and the OpenAPI schema for the
//! route under the official Kotlin SDK's decoding rules (see [`openapi`]).
//!
//! The same scenarios run against real Jellyfin 12.4 in CI to prove the
//! scenarios themselves are right, and against jellyfin-rs to find gaps.

pub mod behaviors;
pub mod fixtures;
pub mod openapi;
pub mod report;
pub mod runner;
pub mod scenario;
pub mod server;

use std::path::{Path, PathBuf};

/// Directory holding the scenario files.
pub fn scenario_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

/// The known-gaps file.
pub fn gaps_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("known-gaps.toml")
}

/// Variables every scenario can use. `media` is the fixture root as the
/// server sees it.
pub fn base_vars(media: &str, user: &str, password: &str) -> runner::Vars {
    [("media", media), ("user", user), ("password", password)]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}
