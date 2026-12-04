//! Start jellyfin-rs in-process on a free local port.

use std::net::SocketAddr;
use std::path::Path;

use jf_core::config::Config;
use jf_db::Db;

/// A running server; stops when dropped.
pub struct Local {
    pub url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Local {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Start a fresh server (empty database, wizard not run) with its data and
/// cache under `dir`.
pub async fn start(dir: &Path) -> anyhow::Result<Local> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let config = Config {
        bind: addr,
        data_dir: dir.join("data"),
        cache_dir: dir.join("cache"),
        scan_interval_minutes: 0,
        // Replays must not reach TMDB or MusicBrainz.
        metadata: jf_core::config::MetadataConfig {
            enabled: false,
            ..Default::default()
        },
        // Scenarios are checked against real Jellyfin, whose downloads are
        // always the original file; phone copies have their own test
        // (jf-api tests/downloads.rs).
        downloads: jf_core::config::Downloads {
            phone_copies: false,
            ..Default::default()
        },
        ffmpeg: std::env::var_os("JF_COMPAT_FFMPEG").map_or_else(|| "ffmpeg".into(), Into::into),
        ffprobe: std::env::var_os("JF_COMPAT_FFPROBE").map_or_else(|| "ffprobe".into(), Into::into),
        ..Config::default()
    };
    std::fs::create_dir_all(&config.data_dir)?;
    std::fs::create_dir_all(&config.cache_dir)?;
    let db = Db::open(&config.data_dir.join("jellyfin.db")).await?;
    let state = jf_api::AppState::new(db, config).await?;
    let svc = jf_api::service(jf_api::app(state));
    let make = axum::ServiceExt::<axum::extract::Request>::into_make_service_with_connect_info::<
        SocketAddr,
    >(svc);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, make).await;
    });
    Ok(Local {
        url: format!("http://{addr}"),
        task,
    })
}
