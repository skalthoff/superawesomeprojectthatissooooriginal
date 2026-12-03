//! Run the client scenarios against any Jellyfin-compatible server.
//!
//! ```sh
//! # A fresh real Jellyfin (wizard not run), media mounted at /media:
//! jf-compat --url http://localhost:8096 --media /tmp/jf-media --server-media /media
//! # jellyfin-rs, started in-process:
//! jf-compat --media /tmp/jf-media
//! ```

use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;
use jf_compat::{base_vars, fixtures, report, runner, scenario, server};

#[derive(Parser)]
struct Args {
    /// Server to test. Without it, jellyfin-rs is started in-process.
    #[arg(long)]
    url: Option<String>,
    /// Where to generate the fixture media.
    #[arg(long)]
    media: PathBuf,
    /// The fixture directory as the server sees it (e.g. inside a container).
    #[arg(long)]
    server_media: Option<String>,
    /// Scenario directory.
    #[arg(long)]
    scenarios: Option<PathBuf>,
    /// Only run scenarios whose id contains this text (setup always runs).
    #[arg(long)]
    only: Option<String>,
    /// Write the Markdown report here.
    #[arg(long)]
    report: Option<PathBuf>,
    #[arg(long, default_value = "compat-admin")]
    user: String,
    #[arg(long, default_value = "compat-pass-1")]
    password: String,
    /// Exit non-zero if any step fails.
    #[arg(long)]
    strict: bool,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let ffmpeg =
        std::env::var_os("JF_COMPAT_FFMPEG").map_or_else(|| "ffmpeg".into(), PathBuf::from);
    fixtures::generate(&args.media, &ffmpeg).context("generating fixture media")?;
    let media = std::path::absolute(&args.media)?;

    let tmp = std::env::temp_dir().join(format!("jf-compat-{}", uuid::Uuid::new_v4().simple()));
    let local;
    let url = match &args.url {
        Some(u) => u.clone(),
        None => {
            local = server::start(&tmp).await?;
            local.url.clone()
        }
    };
    let server_media = args
        .server_media
        .clone()
        .unwrap_or_else(|| media.display().to_string());

    let mut all = scenario::load_dir(
        &args
            .scenarios
            .clone()
            .unwrap_or_else(jf_compat::scenario_dir),
    )?;
    if let Some(only) = &args.only {
        all.retain(|s| s.id.starts_with('_') || s.id.contains(only.as_str()));
    }
    let mut r = runner::Runner::new(&url, base_vars(&server_media, &args.user, &args.password));
    let results = r.run_all(&all).await;
    let server = format!(
        "{} {} at {url}",
        r.globals.get("product").map_or("?", String::as_str),
        r.globals.get("version").map_or("?", String::as_str)
    );
    let total = jf_compat::openapi::coverage(&r.spec, &r.coverage).len();
    let md = report::markdown(&server, &results, r.coverage.len(), total);
    print!("{md}");
    if let Some(p) = &args.report {
        std::fs::write(p, &md)?;
    }
    let _ = std::fs::remove_dir_all(&tmp);
    let failed = results
        .iter()
        .flat_map(|s| &s.steps)
        .filter(|s| s.outcome != runner::Outcome::Pass)
        .count();
    if args.strict && failed > 0 {
        anyhow::bail!("{failed} steps did not pass");
    }
    Ok(())
}
