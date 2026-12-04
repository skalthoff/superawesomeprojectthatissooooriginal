//! jellyfin-rs: a Jellyfin-compatible media server.

mod healthcheck;
mod import;

use std::path::PathBuf;

use anyhow::Context;
use clap::{Parser, Subcommand};
use jf_api::AppState;
use jf_core::config::Config;
use jf_db::Db;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Path to the TOML config file. Defaults apply when omitted.
    #[arg(short, long, env = "JELLYFIN_RS_CONFIG", global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

/// What to do. With no subcommand the server runs.
#[derive(Subcommand)]
enum Command {
    /// Run the server (the default).
    Serve,
    /// Ask the running server's `/health` endpoint whether it is up.
    /// Exits 0 when healthy, 1 otherwise. Used by the Docker HEALTHCHECK.
    Healthcheck {
        /// Seconds to wait for an answer.
        #[arg(long, default_value_t = 5)]
        timeout: u64,
    },
    /// Check transcoding on this machine: which GPU encoders and tone
    /// mappers work, and whether segments line up across seeks and
    /// quality levels on every pipeline. Exits 1 if anything fails.
    TranscodeSelftest,
    /// Carry users, signed-in devices, history, favourites, playlists and
    /// metadata over from the old Jellyfin servers into a fresh data folder.
    /// Run with this server and the old ones stopped.
    Import(import::ImportArgs),
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let mut config = Config::load(args.config.as_deref())?;
    config.apply_env(|k| std::env::var(k).ok());
    match args.command.unwrap_or(Command::Serve) {
        Command::Serve => serve(config).await,
        Command::Import(a) => {
            init_tracing();
            import::run(config, a).await
        }
        Command::Healthcheck { timeout } => {
            match healthcheck::check(&config, std::time::Duration::from_secs(timeout)).await {
                Ok(()) => Ok(()),
                Err(e) => {
                    eprintln!("unhealthy: {e:#}");
                    std::process::exit(1);
                }
            }
        }
        Command::TranscodeSelftest => transcode_selftest(&config).await,
    }
}

async fn transcode_selftest(config: &Config) -> anyhow::Result<()> {
    println!("Probing the GPU...");
    let hw = jf_transcode::detect(&config.ffmpeg, &config.transcoding).await;
    let work = config.cache_dir.join("transcode-selftest");
    if work.exists() {
        std::fs::remove_dir_all(&work)?;
    }
    std::fs::create_dir_all(&work).with_context(|| format!("creating {}", work.display()))?;
    println!(
        "Encoding test clips in {} (takes a minute or two)...",
        work.display()
    );
    let report = jf_transcode::selftest::run(&config.ffmpeg, &config.ffprobe, &hw, &work).await;
    for line in &report.lines {
        println!("{line}");
    }
    let trickplay_failures = trickplay_selftest(config, &hw, &work).await;
    let _ = std::fs::remove_dir_all(&work);
    let failures = report.failures + trickplay_failures;
    if failures > 0 {
        eprintln!("{failures} check(s) failed");
        std::process::exit(1);
    }
    println!("all checks passed");
    Ok(())
}

/// Trickplay thumbnails from an SDR H.264 clip and a 10-bit HDR HEVC one,
/// the way the background job makes them. Returns the number of failures.
async fn trickplay_selftest(
    config: &Config,
    hw: &jf_transcode::Hardware,
    work: &std::path::Path,
) -> usize {
    let clips: [(&str, &[&str], Option<&str>); 2] = [
        (
            "sdr-h264",
            &[
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
            ],
            None,
        ),
        (
            "hdr-hevc",
            &[
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p10le",
                "-color_primaries",
                "bt2020",
                "-color_trc",
                "smpte2084",
                "-colorspace",
                "bt2020nc",
            ],
            Some("smpte2084"),
        ),
    ];
    let root = work.join("trickplay");
    let generator =
        jf_trickplay::Generator::new(config.ffmpeg.clone(), root, config.trickplay.clone(), hw);
    let mut failures = 0;
    for (name, codec, transfer) in clips {
        let clip = work.join(format!("trickplay-{name}.mkv"));
        let made = tokio::process::Command::new(&config.ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
            .args(["-i", "testsrc2=size=1920x1080:rate=24", "-t", "40"])
            .args(codec)
            .args(["-g", "48"])
            .arg(&clip)
            .output()
            .await
            .is_ok_and(|o| o.status.success());
        if !made {
            println!("trickplay {name}: skipped (this ffmpeg can't make the test clip)");
            continue;
        }
        let info = serde_json::json!({
            "Streams": [{
                "Type": "Video", "Index": 0, "Width": 1920, "Height": 1080,
                "AspectRatio": "16:9", "ColorTransfer": transfer,
            }],
        });
        let c = jf_db::TrickplayCandidate {
            id: jf_core::id::JfId::new_random(),
            path: clip.to_string_lossy().into_owned(),
            run_time_ticks: 40 * 10_000_000,
            media_info: Some(info),
            changed: false,
            save_with_media: false,
        };
        let started = std::time::Instant::now();
        match generator.run(&c).await {
            Ok((sets, how)) => {
                let s = sets.first();
                let on = match how {
                    jf_trickplay::Thumbs::Made { gpu: true } => "GPU (VA-API decode)",
                    _ => "CPU",
                };
                println!(
                    "trickplay {name}: ok on the {on}, {} thumbnails at {}x{} in {} ms",
                    s.map_or(0, |s| s.thumbnail_count),
                    s.map_or(0, |s| s.width),
                    s.map_or(0, |s| s.height),
                    started.elapsed().as_millis()
                );
            }
            Err(e) => {
                println!("trickplay {name}: FAILED: {e}");
                failures += 1;
            }
        }
    }
    failures
}

fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,sqlx=warn,tower_http=info")),
        )
        .init();
}

async fn serve(config: Config) -> anyhow::Result<()> {
    init_tracing();

    std::fs::create_dir_all(&config.cache_dir)
        .with_context(|| format!("creating cache dir {}", config.cache_dir.display()))?;

    // A restore asked for before the last stop replaces the database now,
    // before it is opened.
    jf_api::backup::apply_pending_restore(&config);

    let db_path = config.database_path();
    let db = Db::open(&db_path)
        .await
        .with_context(|| format!("opening database {}", db_path.display()))?;
    let bind = config.bind;
    let state = AppState::new(db.clone(), config).await?;
    let settings = state.settings().await;
    tracing::info!(
        version = jf_core::IMPL_VERSION,
        api = jf_core::COMPAT_API_VERSION,
        server = %settings.server_name,
        id = %settings.server_id,
        wizard_done = settings.startup_wizard_completed,
        "starting"
    );
    if state.config.web_dir.is_none() {
        tracing::warn!("no web_dir configured; serving the API only");
    }

    state.transcoder.spawn_eviction();

    let periodic = (state.config.scan_interval_minutes > 0).then(|| {
        state
            .refresher
            .spawn_periodic(std::time::Duration::from_secs(
                state.config.scan_interval_minutes * 60,
            ))
    });

    // Rebuilds only when plays or the library changed since the last
    // build, and not while a library refresh is still changing items.
    let refreshing = state.refresher.clone();
    let recommend = state
        .recommender
        .spawn_periodic(std::time::Duration::from_secs(15 * 60), move || {
            refreshing.any_running()
        });
    // Intro and credits detection, after each library refresh.
    let detector = state.config.detect_segments.then(|| {
        jf_segments::detector::Detector::new(
            state.db.clone(),
            &state.config.ffmpeg,
            &state.config.cache_dir,
        )
        .spawn(state.refresher.subscribe())
    });

    // Seek-bar thumbnails, after each library refresh (or when asked).
    let trickplay = state.trickplay.clone().spawn(state.refresher.subscribe());
    let nightly = state.config.backup.nightly.then(|| {
        state.backups.clone().spawn_nightly(
            state.db.clone(),
            state.config.backup.hour,
            state.config.backup.keep,
        )
    });
    let stop = state.shutdown.clone();

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    tracing::info!(%bind, "listening");

    let svc = jf_api::service(jf_api::app(state));
    axum::serve(listener, tower_make(svc))
        .with_graceful_shutdown(async move {
            tokio::select! {
                () = shutdown_signal() => {}
                () = stop.notified() => tracing::warn!("stopping for a restore"),
            }
        })
        .await?;

    trickplay.abort();
    if let Some(n) = nightly {
        n.abort();
    }

    if let Some(p) = periodic {
        p.abort();
    }
    recommend.abort();
    if let Some(d) = detector {
        d.abort();
    }
    db.close().await;
    tracing::info!("stopped");
    Ok(())
}

fn tower_make(
    svc: jf_api::Service,
) -> axum::extract::connect_info::IntoMakeServiceWithConnectInfo<
    jf_api::Service,
    std::net::SocketAddr,
> {
    axum::ServiceExt::<axum::extract::Request>::into_make_service_with_connect_info(svc)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
    tracing::info!("shutting down");
}
