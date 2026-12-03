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
    /// Where to look up lyrics for tracks that have none (LRCLIB); empty
    /// turns internet lyrics off.
    pub lrclib_url: String,
    /// Minutes between automatic scans of every library; 0 turns them off.
    pub scan_interval_minutes: u64,
    /// Find intros and credits in TV episodes after each scan (audio
    /// fingerprints, on the CPU at low priority).
    pub detect_segments: bool,
    /// How video is transcoded: GPU, quality ladder, segment cache.
    pub transcoding: Transcoding,
}

/// Which hardware does the video work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HwAccel {
    /// Try Intel QSV, then VA-API, then the CPU; the startup self-test
    /// picks the first that works.
    Auto,
    Qsv,
    Vaapi,
    /// CPU only (libx264).
    None,
}

/// How HDR is tone mapped to SDR on the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TonemapMethod {
    /// OpenCL if it works, otherwise the VA-API video processor.
    Auto,
    /// `tonemap_opencl` (better quality, needs Intel's OpenCL runtime).
    Opencl,
    /// `tonemap_vaapi` (fixed-function, lowest power).
    Vpp,
    /// Never tone map; HDR sources are sent to SDR clients untouched.
    Off,
}

/// The `[transcoding]` table.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Transcoding {
    pub hw_accel: HwAccel,
    /// The GPU's render node. kenmore's Arc A380 is `/dev/dri/renderD128`.
    pub render_node: PathBuf,
    pub tonemap: TonemapMethod,
    /// Transcodes the GPU runs at once before new ones go to the CPU.
    pub max_gpu_jobs: usize,
    /// Transcodes the CPU runs at once; more wait for a free slot.
    pub max_cpu_jobs: usize,
    /// Target segment length in seconds. Shorter starts and seeks faster;
    /// it is rounded to a whole number of frames per file.
    pub segment_seconds: f64,
    /// Size budget for kept segments, in GB. Watched segments stay until
    /// the cache is over budget, oldest first.
    pub cache_max_gb: u64,
    /// Highest number of quality levels offered to adaptive players.
    pub max_levels: usize,
}

impl Default for Transcoding {
    fn default() -> Self {
        Self {
            hw_accel: HwAccel::Auto,
            render_node: PathBuf::from("/dev/dri/renderD128"),
            tonemap: TonemapMethod::Auto,
            max_gpu_jobs: 6,
            max_cpu_jobs: 2,
            segment_seconds: 3.0,
            cache_max_gb: 100,
            max_levels: 4,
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
            lrclib_url: "https://lrclib.net".to_owned(),
            scan_interval_minutes: 12 * 60,
            detect_segments: true,
            transcoding: Transcoding::default(),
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
    fn transcoding_table() {
        let c = Config::parse(
            r#"
            [transcoding]
            hw_accel = "qsv"
            tonemap = "vpp"
            cache_max_gb = 20
            "#,
        )
        .unwrap();
        assert_eq!(c.transcoding.hw_accel, HwAccel::Qsv);
        assert_eq!(c.transcoding.tonemap, TonemapMethod::Vpp);
        assert_eq!(c.transcoding.cache_max_gb, 20);
        assert_eq!(c.transcoding.max_gpu_jobs, 6);
        assert!(Config::parse("[transcoding]\nhw_accel = \"cuda\"").is_err());
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(Config::parse("bnid = \"x\"").is_err());
    }
}
