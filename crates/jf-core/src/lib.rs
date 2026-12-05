//! Shared domain types, configuration and helpers for jellyfin-rs.
//!
//! This crate has no I/O beyond reading the config file. Everything else
//! (database, HTTP, media tools) depends on it, never the other way round.

pub mod background;
pub mod config;
pub mod id;
pub mod item;
pub mod localization;
pub mod media;
pub mod ratings;

/// Product name reported to clients.
pub const PRODUCT_NAME: &str = "Jellyfin Server";

/// The Jellyfin API version this server is compatible with.
///
/// Clients gate features on the reported version, so this tracks the
/// upstream API we emulate, not this crate's own version.
pub const COMPAT_API_VERSION: &str = "10.11.0";

/// This implementation's own version.
pub const IMPL_VERSION: &str = env!("CARGO_PKG_VERSION");
