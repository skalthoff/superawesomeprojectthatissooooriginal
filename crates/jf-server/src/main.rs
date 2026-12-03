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
    }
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

    let periodic = (state.config.scan_interval_minutes > 0).then(|| {
        state
            .refresher
            .spawn_periodic(std::time::Duration::from_secs(
                state.config.scan_interval_minutes * 60,
            ))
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

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("binding {bind}"))?;
    tracing::info!(%bind, "listening");

    let svc = jf_api::service(jf_api::app(state));
    axum::serve(listener, tower_make(svc))
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    if let Some(p) = periodic {
        p.abort();
    }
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
