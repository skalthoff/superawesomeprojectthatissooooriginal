//! `jellyfin-rs import`: carry everything over from the old Jellyfin servers.
//!
//! The import writes a staging database next to the real one and moves it
//! into place only when every step succeeded, so a failure halfway leaves
//! the data folder as it was and the import can simply be run again.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use jf_core::config::Config;
use jf_db::Db;
use jf_import::{Options, Report, Source};
use jf_media::Prober;
use jf_service::Refresher;

/// Arguments of `jellyfin-rs import`.
#[derive(clap::Args, Debug)]
pub struct ImportArgs {
    /// The video server's config folder (holds `data/jellyfin.db`,
    /// `root/default` and `metadata`). Its users keep their ids and its
    /// server id is kept.
    #[arg(long)]
    video: Option<PathBuf>,

    /// The music server's config folder. Users with the same name as on
    /// the video server are merged into that account.
    #[arg(long)]
    music: Option<PathBuf>,

    /// The config folder's path inside the old containers.
    #[arg(long, default_value = "/config")]
    old_config_path: String,

    /// Media folder as the old containers saw it, and as it is mounted
    /// here: `--map-path /media=/mnt/speedy`. Repeatable. Not needed when
    /// the media is mounted at the same path.
    #[arg(long = "map-path", value_name = "OLD=NEW", value_parser = parse_map)]
    map_path: Vec<(String, String)>,

    /// Time zone the old servers ran in (Playback Reporting stores local
    /// times), e.g. `America/Los_Angeles`. Defaults to `$TZ`, then UTC.
    #[arg(long, env = "TZ")]
    timezone: Option<String>,

    /// Import into a scratch database, print what would be imported and
    /// throw it away. The data folder is left untouched (apart from copied
    /// images).
    #[arg(long)]
    dry_run: bool,

    /// Skip scanning the libraries. Accounts and history are imported, but
    /// metadata and images are only attached to items already present.
    #[arg(long)]
    no_scan: bool,

    /// Signed-in devices unused for longer than this many days aren't
    /// carried over (old test and dev clients). 0 keeps them all.
    #[arg(long, default_value_t = 90, value_name = "DAYS")]
    keep_sessions_days: u32,

    /// Only create and scan the libraries, into `import-prescan.db` in the
    /// data folder, while the old servers keep running. A later import
    /// starts from it and only scans what changed, so the changeover takes
    /// minutes instead of a full first scan. Run it again to catch up.
    #[arg(long, conflicts_with_all = ["dry_run", "no_scan"])]
    prescan: bool,

    /// Ignore an existing `import-prescan.db` and scan from scratch.
    #[arg(long, conflicts_with = "prescan")]
    no_prescan: bool,
}

fn parse_map(s: &str) -> Result<(String, String), String> {
    let (from, to) = s
        .split_once('=')
        .ok_or_else(|| format!("expected OLD=NEW, got {s:?}"))?;
    if !from.starts_with('/') || !to.starts_with('/') {
        return Err(format!("both sides must be absolute paths: {s:?}"));
    }
    Ok((from.to_owned(), to.to_owned()))
}

/// The database file plus its WAL and shared-memory files.
fn db_files(path: &Path) -> [PathBuf; 3] {
    let with = |suffix: &str| {
        let mut p = path.as_os_str().to_owned();
        p.push(suffix);
        PathBuf::from(p)
    };
    [path.to_owned(), with("-wal"), with("-shm")]
}

fn remove_db(path: &Path) -> std::io::Result<()> {
    for f in db_files(path) {
        match std::fs::remove_file(&f) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

pub async fn run(config: Config, args: ImportArgs) -> anyhow::Result<()> {
    let mut sources = Vec::new();
    for (label, dir) in [("video", &args.video), ("music", &args.music)] {
        let Some(dir) = dir else { continue };
        if !dir.join("data").join("jellyfin.db").is_file() {
            bail!(
                "{label}: {} has no data/jellyfin.db; pass the old container's /config folder",
                dir.display()
            );
        }
        sources.push(Source {
            config_dir: dir.clone(),
            config_prefix: args.old_config_path.clone(),
            label: label.to_owned(),
            path_map: args.map_path.clone(),
        });
    }
    if sources.is_empty() {
        bail!("nothing to import: pass --video and/or --music");
    }
    let timezone = match args.timezone.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(tz) => Some(
            tz.parse::<chrono_tz::Tz>()
                .map_err(|e| anyhow::anyhow!("--timezone {tz:?}: {e}"))?,
        ),
    };

    if args.prescan {
        return prescan(&config, &sources).await;
    }

    // Refuse before doing any work if the real database already has users.
    // A dry run never touches it, so it can run beside a trial database.
    let target = config.database_path();
    if target.is_file() && !args.dry_run {
        let db = Db::open(&target)
            .await
            .with_context(|| format!("opening {}", target.display()))?;
        let users = db.user_count().await?;
        db.close().await;
        if users > 0 {
            bail!(
                "{} already has {users} user(s); the import needs a fresh data folder \
                 (stop the server and move the database aside, or use --dry-run)",
                target.display()
            );
        }
    }

    let staging = config.data_dir.join("import-staging.db");
    remove_db(&staging).context("removing an old staging database")?;
    let prescanned = config.data_dir.join(PRESCAN_DB);
    let use_prescan = !args.no_prescan && !args.no_scan && prescanned.is_file();
    if use_prescan {
        // Closed with a checkpoint after the prescan: the main file is the
        // whole database.
        std::fs::copy(&prescanned, &staging)
            .with_context(|| format!("copying {}", prescanned.display()))?;
        tracing::info!(prescan = %prescanned.display(), "starting from the prescanned libraries");
    }
    let db = Db::open(&staging)
        .await
        .with_context(|| format!("creating {}", staging.display()))?;
    // Cover art taken from tracks goes where the server keeps it, so it
    // is still there once the import's container is gone.
    let refresher = Refresher::new(
        db.clone(),
        Prober::new(&config.ffprobe, config.probe_concurrency),
    )
    .with_music(jf_service::MusicOptions {
        art_dir: config.data_dir.join("metadata").join("music-art"),
        concurrency: config.music_scan_concurrency,
    });
    // A dry run may run beside a live server: copied images go to a scratch
    // folder that is removed afterwards, and trickplay tiles aren't copied
    // at all (tens of GB, and they would land in the server's own folder).
    let scratch = config.data_dir.join("import-dry-run");
    if args.dry_run {
        let _ = std::fs::remove_dir_all(&scratch);
    }
    let opts = Options {
        scan: !args.no_scan,
        image_dir: if args.dry_run {
            scratch.join("images")
        } else {
            config.data_dir.join("metadata").join("imported")
        },
        trickplay_dir: (!args.dry_run).then(|| config.trickplay_dir()),
        timezone,
        session_max_age_days: (args.keep_sessions_days > 0).then_some(args.keep_sessions_days),
    };
    tracing::info!(
        sources = sources.len(),
        staging = %staging.display(),
        dry_run = args.dry_run,
        "importing"
    );
    let result = jf_import::import(&db, &refresher, &sources, &opts).await;
    let settings = db.server_settings("Jellyfin").await;
    db.close().await;

    if args.dry_run {
        let _ = std::fs::remove_dir_all(&scratch);
    }
    let reports = match result {
        Ok(r) => r,
        Err(e) => {
            let _ = remove_db(&staging);
            return Err(e).context("import failed; the data folder was left as it was");
        }
    };
    for (label, report) in &reports {
        print_report(label, report);
    }
    if let Ok(s) = settings {
        println!("server: {:?} ({})", s.server_name, s.server_id);
    }

    if args.dry_run {
        remove_db(&staging)?;
        println!(
            "dry run: nothing was written to {}; trickplay tiles were not copied",
            target.display()
        );
        return Ok(());
    }
    // Db::close checkpointed the WAL, so the main file is complete; drop
    // the empty target (if the server was started once) and move in.
    remove_db(&target).with_context(|| format!("replacing {}", target.display()))?;
    for (from, to) in db_files(&staging).iter().zip(db_files(&target)) {
        if from.exists() {
            std::fs::rename(from, &to)
                .with_context(|| format!("moving {} to {}", from.display(), to.display()))?;
        }
    }
    if use_prescan {
        // Its libraries now live in the real database.
        remove_db(&prescanned)?;
    }
    println!("imported into {}", target.display());
    Ok(())
}

/// Where `--prescan` keeps its libraries, in the data folder.
const PRESCAN_DB: &str = "import-prescan.db";

async fn prescan(config: &Config, sources: &[Source]) -> anyhow::Result<()> {
    let path = config.data_dir.join(PRESCAN_DB);
    let db = Db::open(&path)
        .await
        .with_context(|| format!("opening {}", path.display()))?;
    let refresher = Refresher::new(
        db.clone(),
        Prober::new(&config.ffprobe, config.probe_concurrency),
    );
    let started = std::time::Instant::now();
    let result = jf_import::prescan(&db, &refresher, sources).await;
    let libraries = db.libraries().await;
    db.close().await;
    let created = result.context("prescan failed")?;
    for (label, n) in created {
        println!("{label}: {n} new libraries");
    }
    for l in libraries.unwrap_or_default() {
        println!("library {:?}: {}", l.name, l.paths.join(", "));
    }
    println!(
        "prescan done in {}s into {}; the import will start from it",
        started.elapsed().as_secs(),
        path.display()
    );
    Ok(())
}

fn print_report(label: &str, r: &Report) {
    println!("== {label} ==");
    println!(
        "users: {} new, {} merged into an existing account, {} profile pictures",
        r.users, r.users_merged, r.user_images
    );
    println!(
        "signed-in devices: {} ({} unused for too long, left behind), API keys: {}",
        r.sessions, r.sessions_stale, r.api_keys
    );
    println!("activity log entries: {}", r.activity_log);
    println!(
        "libraries: {} ({} tile pictures)",
        r.libraries, r.library_images
    );
    println!(
        "collections: {} with {} of {} entries; playlists: {} new, {} merged by name, {} of {} entries ({} already in the merged playlist); {} entries naming no item (dropped)",
        r.collections,
        r.collection_items,
        r.collection_entries_read,
        r.playlists,
        r.playlists_merged,
        r.playlist_items,
        r.playlist_entries_read,
        r.playlist_entries_already,
        r.entries_unresolved
    );
    println!(
        "items: {} matched, {} not found on disk; images: {} (+{} cast photos); stream info carried over for {} ({} changed since, probed again)",
        r.items_matched,
        r.items_unmatched,
        r.images,
        r.name_images,
        r.media_info,
        r.media_info_stale
    );
    println!(
        "watch state: {} rows read, merged into {} ({} played, {} favourites); {} for items not found yet (kept); {} detached rows recovered, {} unmatched and dropped",
        r.user_data_rows,
        r.user_data,
        r.user_data_played,
        r.user_data_favorites,
        r.user_data_unattached,
        r.user_data_recovered,
        r.user_data_dropped
    );
    println!(
        "display preferences: {}, media segments: {}, Playback Reporting events: {}, merged versions: {}",
        r.display_preferences, r.segments, r.play_events, r.merged_versions
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_maps_parse() {
        assert_eq!(
            parse_map("/media=/mnt/speedy").unwrap(),
            ("/media".to_owned(), "/mnt/speedy".to_owned())
        );
        assert!(parse_map("media=/x").is_err());
        assert!(parse_map("/x").is_err());
    }
}
