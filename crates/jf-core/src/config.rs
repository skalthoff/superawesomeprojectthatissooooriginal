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
    /// A local copy of the whole LRCLIB database, looked in before the
    /// LRCLIB website.
    pub lrclib_dump: LrclibDumpConfig,
    /// Minutes between automatic scans of every library; 0 turns them off.
    pub scan_interval_minutes: u64,
    /// Internet metadata (TMDB, MusicBrainz, ...).
    pub metadata: MetadataConfig,
    /// OpenSubtitles.com, for subtitle search and download.
    pub opensubtitles: OpenSubtitlesConfig,
    /// Find intros and credits in TV episodes after each scan (audio
    /// fingerprints, on the CPU at low priority).
    pub detect_segments: bool,
    /// How video is transcoded: GPU, quality ladder, segment cache.
    pub transcoding: Transcoding,
    /// Small copies for phone downloads.
    pub downloads: Downloads,
    /// Seek-bar preview thumbnails.
    pub trickplay: TrickplayConfig,
    /// Database backups (the dashboard's Backups page, and nightly ones).
    pub backup: BackupConfig,
    /// Spotify and Tidal: account linking, sync and share links.
    pub streaming: StreamingConfig,
}

/// The `[lrclib_dump]` table: LRCLIB's published database dump, kept
/// locally so lyrics are matched without asking the website, which is only
/// asked about tracks the dump doesn't have.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LrclibDumpConfig {
    /// Where the dump is downloaded, unpacked and kept (hundreds of GB
    /// while a new one is unpacked; put it on a big disk). Unset: no dump.
    pub dir: Option<PathBuf>,
    /// Download newer dumps by themselves (the "Refresh LRCLIB lyrics
    /// database" task). Off: only a dump placed in `dir` by hand is used.
    pub auto_download: bool,
    /// Where the list of published dumps is (JSON, as lrclib.net's
    /// db-dumps page reads it).
    pub list_url: String,
    /// Where dump files are downloaded from (`<base_url>/<file name>`).
    pub download_url: String,
}

impl Default for LrclibDumpConfig {
    fn default() -> Self {
        Self {
            dir: None,
            auto_download: true,
            list_url: "https://lrclib-db-dumps.bu3nnyut4y9jfkdg.workers.dev".to_owned(),
            download_url: "https://db-dumps.lrclib.net".to_owned(),
        }
    }
}

/// The `[streaming]` section: Spotify and Tidal. Each service is on once
/// its app's client id is set. Credentials can also come from the
/// environment (`JELLYFIN_RS_SPOTIFY_CLIENT_ID`, `..._SPOTIFY_CLIENT_SECRET`,
/// `..._TIDAL_CLIENT_ID`, `..._TIDAL_CLIENT_SECRET`, `..._PUBLIC_URL`,
/// `..._SHARE_URL`), which wins over the file.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamingConfig {
    /// The server's address as people's browsers reach it, such as
    /// `https://jellyfin.example.com`. Sign-in redirect URLs are built
    /// from it; without it they follow the request's own host.
    pub public_url: Option<String>,
    /// The public address of share pages, such as `https://tunez.example.com`.
    pub share_url: Option<String>,
    pub spotify_client_id: Option<String>,
    pub spotify_client_secret: Option<Secret>,
    pub tidal_client_id: Option<String>,
    pub tidal_client_secret: Option<Secret>,
}

/// The `[trickplay]` table: seek-bar preview thumbnails, made in the
/// background at low priority, in Jellyfin's tile layout.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TrickplayConfig {
    /// Make thumbnails for new videos. Off: existing ones are still served.
    pub enabled: bool,
    /// Thumbnail widths in pixels; one tile set each.
    pub widths: Vec<u32>,
    /// Milliseconds between thumbnails (at least 1000).
    pub interval_ms: u32,
    /// Thumbnails per tile image, across and down.
    pub tile_width: u32,
    pub tile_height: u32,
    /// Decode on the GPU (VA-API) when one works; the CPU otherwise.
    pub hw_decode: bool,
    /// Take thumbnails from keyframes only: ten or more times faster (the
    /// decoder skips every other frame), but a thumbnail can be a few
    /// seconds off its time. On by default: kenmore has ~10,000 videos to
    /// catch up on. The CPU fallback always does this.
    pub keyframes_only: bool,
    /// JPEG quality as ffmpeg's `-q:v` (2 best, 31 worst).
    pub jpeg_qscale: u32,
    /// Old Jellyfin `data/trickplay` folders: tiles found there for an
    /// item (same id) are copied instead of being made again.
    pub import_dirs: Vec<PathBuf>,
}

impl Default for TrickplayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            widths: vec![320],
            interval_ms: 10_000,
            tile_width: 10,
            tile_height: 10,
            hw_decode: true,
            keyframes_only: true,
            jpeg_qscale: 4,
            import_dirs: Vec::new(),
        }
    }
}

/// The `[backup]` table.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BackupConfig {
    /// Where backups are written. Default `<data_dir>/backups`, as
    /// upstream.
    pub dir: Option<PathBuf>,
    /// Make a database backup every night. Off: only on request.
    pub nightly: bool,
    /// Hour of the day (0-23, the server's local time) the nightly one is
    /// ready by: it's made in a quiet moment in the eight hours before.
    pub hour: u32,
    /// Nightly backups kept; older ones are deleted. Backups made from the
    /// dashboard are never deleted automatically.
    pub keep: usize,
}

impl Default for BackupConfig {
    fn default() -> Self {
        Self {
            dir: None,
            nightly: true,
            hour: 4,
            keep: 7,
        }
    }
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
    /// Transcode to AV1, then HEVC, before H.264 when the client plays
    /// them and the GPU encodes them: better picture at the same bitrate.
    /// Off: the client's own order (upstream's behaviour).
    pub prefer_av1: bool,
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
            prefer_av1: true,
        }
    }
}

/// The `[downloads]` table: what phone apps get when they download a film
/// or episode.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Downloads {
    /// Phone apps (Jellyfin for Android, Findroid) get a small copy
    /// encoded on the GPU (AV1 where the phone plays it, else HEVC)
    /// instead of the original file. Off: always the original.
    pub phone_copies: bool,
    /// Tallest picture in a copy.
    pub max_height: i32,
    /// AV1 video bitrate at `max_height`, kbit/s. HEVC copies get about
    /// 1.2x, H.264 about 1.8x. 1000 makes a two-hour film about 1 GB.
    pub av1_kbps: i64,
    /// Size budget for kept copies, GB; the least recently downloaded
    /// go first.
    pub cache_max_gb: u64,
}

impl Default for Downloads {
    fn default() -> Self {
        Self {
            phone_copies: true,
            max_height: 720,
            av1_kbps: 1000,
            cache_max_gb: 30,
        }
    }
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
/// (`JELLYFIN_RS_TMDB_API_KEY`, `JELLYFIN_RS_TMDB_READ_TOKEN`,
/// `JELLYFIN_RS_DISCOGS_TOKEN`), which wins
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
    /// A TMDB v4 API read access token, sent as a bearer token. Used
    /// instead of `tmdb_api_key` when both are set.
    pub tmdb_read_token: Option<Secret>,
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
    /// ListenBrainz API base URL, instead of api.listenbrainz.org.
    pub listenbrainz_url: Option<String>,
    /// ListenBrainz Labs base URL, instead of labs.api.listenbrainz.org.
    pub listenbrainz_labs_url: Option<String>,
    /// The Labs similar-artists dataset name, when the default is retired.
    pub listenbrainz_algorithm: Option<String>,
}

/// The `[opensubtitles]` section. Without an API key subtitle search is
/// off. The account (username and password) raises the daily download
/// limit. Also from `JELLYFIN_RS_OPENSUBTITLES_API_KEY`,
/// `..._USERNAME` and `..._PASSWORD`, which win over the file.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OpenSubtitlesConfig {
    /// An API key from an OpenSubtitles.com consumer.
    pub api_key: Option<Secret>,
    pub username: Option<String>,
    pub password: Option<Secret>,
}

impl Default for MetadataConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            tmdb_api_key: None,
            tmdb_read_token: None,
            discogs_token: None,
            musicbrainz: true,
            musicbrainz_url: None,
            image_dir: None,
            max_backdrops: 3,
            listenbrainz_url: None,
            listenbrainz_labs_url: None,
            listenbrainz_algorithm: None,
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
            lrclib_dump: LrclibDumpConfig::default(),
            scan_interval_minutes: 12 * 60,
            metadata: MetadataConfig::default(),
            opensubtitles: OpenSubtitlesConfig::default(),
            detect_segments: true,
            transcoding: Transcoding::default(),
            downloads: Downloads::default(),
            trickplay: TrickplayConfig::default(),
            backup: BackupConfig::default(),
            streaming: StreamingConfig::default(),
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
        if let Some(t) = secret("JELLYFIN_RS_TMDB_READ_TOKEN") {
            self.metadata.tmdb_read_token = Some(t);
        }
        if let Some(t) = secret("JELLYFIN_RS_DISCOGS_TOKEN") {
            self.metadata.discogs_token = Some(t);
        }
        if let Some(k) = secret("JELLYFIN_RS_OPENSUBTITLES_API_KEY") {
            self.opensubtitles.api_key = Some(k);
        }
        if let Some(u) = get("JELLYFIN_RS_OPENSUBTITLES_USERNAME").filter(|v| !v.trim().is_empty())
        {
            self.opensubtitles.username = Some(u);
        }
        if let Some(p) = secret("JELLYFIN_RS_OPENSUBTITLES_PASSWORD") {
            self.opensubtitles.password = Some(p);
        }
        let plain = |name: &str| {
            get(name)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let st = &mut self.streaming;
        if let Some(v) = plain("JELLYFIN_RS_SPOTIFY_CLIENT_ID") {
            st.spotify_client_id = Some(v);
        }
        if let Some(v) = secret("JELLYFIN_RS_SPOTIFY_CLIENT_SECRET") {
            st.spotify_client_secret = Some(v);
        }
        if let Some(v) = plain("JELLYFIN_RS_TIDAL_CLIENT_ID") {
            st.tidal_client_id = Some(v);
        }
        if let Some(v) = secret("JELLYFIN_RS_TIDAL_CLIENT_SECRET") {
            st.tidal_client_secret = Some(v);
        }
        if let Some(v) = plain("JELLYFIN_RS_PUBLIC_URL") {
            st.public_url = Some(v);
        }
        if let Some(v) = plain("JELLYFIN_RS_SHARE_URL") {
            st.share_url = Some(v);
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

    /// Where backups are written.
    #[must_use]
    pub fn backup_dir(&self) -> PathBuf {
        self.backup
            .dir
            .clone()
            .unwrap_or_else(|| self.data_dir.join("backups"))
    }

    /// Where the server's log files are written (and clients' uploaded
    /// logs), as Jellyfin's `log` directory.
    #[must_use]
    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("log")
    }

    /// Where trickplay tiles are kept (Jellyfin's `data/trickplay`).
    #[must_use]
    pub fn trickplay_dir(&self) -> PathBuf {
        self.data_dir.join("trickplay")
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
    fn shipped_configs_parse() {
        for text in [
            include_str!("../../../deploy/config.toml"),
            include_str!("../../../deploy/kenmore/config.toml"),
        ] {
            Config::parse(text).unwrap();
        }
        let c = Config::parse(include_str!("../../../deploy/kenmore/config.toml")).unwrap();
        assert_eq!(c.lrclib_dump.dir.as_deref(), Some(Path::new("/lrclib")));
        assert!(c.lrclib_dump.auto_download);
    }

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
        assert!(c.metadata.tmdb_read_token.is_none());
        c.apply_env(|k| (k == "JELLYFIN_RS_TMDB_READ_TOKEN").then(|| "eyJtoken".to_owned()));
        assert_eq!(c.metadata.tmdb_read_token, Some(Secret::new("eyJtoken")));
        // Empty variables (compose maps unset ones to "") change nothing.
        c.apply_env(|_| Some(String::new()));
        assert_eq!(c.metadata.tmdb_api_key, Some(Secret::new("from-env")));
        assert!(c.opensubtitles.api_key.is_none());
        let mut o = Config::parse("[opensubtitles]\napi_key = \"k\"\nusername = \"me\"").unwrap();
        o.apply_env(|k| (k == "JELLYFIN_RS_OPENSUBTITLES_PASSWORD").then(|| "pw".to_owned()));
        assert_eq!(o.opensubtitles.api_key, Some(Secret::new("k")));
        assert_eq!(o.opensubtitles.username.as_deref(), Some("me"));
        assert_eq!(o.opensubtitles.password, Some(Secret::new("pw")));
        assert!(!format!("{o:?}").contains("pw"));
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
