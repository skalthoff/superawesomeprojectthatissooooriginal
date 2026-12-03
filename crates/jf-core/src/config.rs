//! Static server configuration, read from a TOML file at startup.
//!
//! Settings the admin changes at runtime (server name, metadata language,
//! wizard state) live in the database instead, so the file can stay
//! read-only and be managed by the OS or a container.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Errors loading the configuration file.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("could not read config file {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid config file {path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
}

/// Top-level configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Address and port to listen on. Jellyfin's default is 8096.
    pub bind: SocketAddr,
    /// Where the database and other persistent state live.
    pub data_dir: PathBuf,
    /// Where regenerable data (image and transcode caches) lives.
    /// Put this on fast storage; on kenmore that is NVMe.
    pub cache_dir: PathBuf,
    /// Directory holding a jellyfin-web build to serve at `/web`.
    /// Optional: without it only the API is served.
    pub web_dir: Option<PathBuf>,
    /// Base URL path when running behind a reverse proxy, e.g. `/jellyfin`.
    pub base_url: String,
    /// Reverse proxies whose `X-Forwarded-For` header is trusted to name
    /// the real client. Needed for the remote-access switch to work behind
    /// a proxy such as nginx-proxy-manager.
    pub known_proxies: Vec<IpAddr>,
    /// The ffmpeg and ffprobe binaries. On kenmore, jellyfin-ffmpeg's
    /// (`/usr/lib/jellyfin-ffmpeg/ffmpeg`) has the Intel QSV drivers.
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    /// How many files to probe at once during a scan.
    pub probe_concurrency: usize,
    /// How many audio files to read tags (and cover art) from at once
    /// while scanning music.
    pub music_scan_concurrency: usize,
    /// Minutes between automatic scans of every library; 0 turns them off.
    pub scan_interval_minutes: u64,
    /// Internet metadata (TMDB, MusicBrainz, ...).
    pub metadata: MetadataConfig,
    /// Find intros and credits in TV episodes after each scan (audio
    /// fingerprints, on the CPU at low priority).
    pub detect_segments: bool,
}

/// A credential: kept out of `Debug` output and logs.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    #[must_use]
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// The `[metadata]` section: internet metadata providers.
///
/// Credentials can also come from the environment
/// (`JELLYFIN_RS_TMDB_API_KEY`, `JELLYFIN_RS_DISCOGS_TOKEN`), which wins
/// over the file, so a key never has to sit in a config file that is
/// checked in or baked into an image.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetadataConfig {
    /// Look up new items on the internet. Off: only NFO files, local
    /// images and imported metadata are used.
    pub enabled: bool,
    /// The server owner's own TMDB API key (v3 key or v4 read token).
    /// Without it, movies and series get no internet metadata.
    pub tmdb_api_key: Option<Secret>,
    /// A Discogs personal access token, for artist photos and biographies.
    pub discogs_token: Option<Secret>,
    /// MusicBrainz (and the Cover Art Archive) for albums and artists.
    pub musicbrainz: bool,
    /// A MusicBrainz mirror's `/ws/2` URL, instead of musicbrainz.org.
    pub musicbrainz_url: Option<String>,
    /// Where downloaded artwork is kept. Default `<data_dir>/metadata/images`.
    /// It is not a cache: re-downloading 20,000 album covers takes hours.
    pub image_dir: Option<PathBuf>,
    /// Backdrops downloaded per movie or series.
    pub max_backdrops: usize,
}

impl Default for MetadataConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tmdb_api_key: None,
            discogs_token: None,
            musicbrainz: true,
            musicbrainz_url: None,
            image_dir: None,
            max_backdrops: 3,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([0, 0, 0, 0], 8096)),
            data_dir: PathBuf::from("data"),
            cache_dir: PathBuf::from("data/cache"),
            web_dir: None,
            base_url: String::new(),
            known_proxies: Vec::new(),
            ffmpeg: PathBuf::from("ffmpeg"),
            ffprobe: PathBuf::from("ffprobe"),
            probe_concurrency: 4,
            music_scan_concurrency: 8,
            scan_interval_minutes: 12 * 60,
            metadata: MetadataConfig::default(),
            detect_segments: true,
        }
    }
}

impl Config {
    /// Load configuration from `path`, or defaults if `path` is `None`.
    pub fn load(path: Option<&Path>) -> Result<Self, ConfigError> {
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::parse(&text).map_err(|source| ConfigError::Parse {
            path: path.to_owned(),
            source,
        })
    }

    /// Take credentials from the environment, over the file's. `get` reads
    /// a variable (`std::env::var(..).ok()` in the server).
    pub fn apply_env(&mut self, get: impl Fn(&str) -> Option<String>) {
        let secret = |name: &str| get(name).filter(|v| !v.trim().is_empty()).map(Secret::new);
        if let Some(k) = secret("JELLYFIN_RS_TMDB_API_KEY") {
            self.metadata.tmdb_api_key = Some(k);
        }
        if let Some(t) = secret("JELLYFIN_RS_DISCOGS_TOKEN") {
            self.metadata.discogs_token = Some(t);
        }
    }

    /// Where downloaded artwork is kept.
    #[must_use]
    pub fn image_dir(&self) -> PathBuf {
        self.metadata
            .image_dir
            .clone()
            .unwrap_or_else(|| self.data_dir.join("metadata").join("images"))
    }

    /// Parse configuration from TOML text.
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        let mut config: Self = toml::from_str(text)?;
        config.base_url = normalise_base_url(&config.base_url);
        Ok(config)
    }

    /// Path of the SQLite database file.
    #[must_use]
    pub fn database_path(&self) -> PathBuf {
        self.data_dir.join("jellyfin-rs.db")
    }
}

/// `jellyfin/` and `/jellyfin/` both become `/jellyfin`; empty stays empty.
fn normalise_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("/{trimmed}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() {
        let c = Config::parse("").unwrap();
        assert_eq!(c.bind.port(), 8096);
        assert!(c.web_dir.is_none());
    }

    #[test]
    fn parses_fields_and_normalises_base_url() {
        let c = Config::parse(
            r#"
            bind = "127.0.0.1:9000"
            data_dir = "/var/lib/jellyfin-rs"
            web_dir = "/usr/share/jellyfin/web"
            base_url = "jellyfin/"
            known_proxies = ["172.18.0.2"]
            "#,
        )
        .unwrap();
        assert_eq!(c.bind.port(), 9000);
        assert_eq!(c.base_url, "/jellyfin");
        assert_eq!(c.known_proxies, vec![IpAddr::from([172, 18, 0, 2])]);
        assert_eq!(
            c.database_path(),
            PathBuf::from("/var/lib/jellyfin-rs/jellyfin-rs.db")
        );
    }

    #[test]
    fn metadata_section_and_env() {
        let mut c = Config::parse(
            r#"
            [metadata]
            tmdb_api_key = "from-file"
            max_backdrops = 1
            "#,
        )
        .unwrap();
        assert_eq!(c.metadata.tmdb_api_key, Some(Secret::new("from-file")));
        assert!(c.metadata.musicbrainz);
        assert_eq!(c.metadata.max_backdrops, 1);
        assert!(!format!("{c:?}").contains("from-file"));
        assert_eq!(c.image_dir(), PathBuf::from("data/metadata/images"));

        c.apply_env(|k| (k == "JELLYFIN_RS_TMDB_API_KEY").then(|| "from-env".to_owned()));
        assert_eq!(c.metadata.tmdb_api_key, Some(Secret::new("from-env")));
        assert!(c.metadata.discogs_token.is_none());
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(Config::parse("bnid = \"x\"").is_err());
    }
}
