//! Backups: a zip in the backup folder holding a snapshot of the database
//! (and, if asked, the metadata images and trickplay tiles), with a
//! `manifest.json` in Jellyfin's shape so the dashboard's Backups page
//! lists them.
//!
//! The snapshot is taken with `VACUUM INTO` while the server runs. A
//! restore can't swap the database under a running server, so it is
//! written down as pending and the server stops; on the next start (the
//! container restarts it), before the database is opened, the archive's
//! database replaces the current one. The replaced file is kept beside it
//! as `jellyfin-rs.db.before-restore`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, Utc};
use jf_core::config::Config;
use jf_db::Db;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MANIFEST: &str = "manifest.json";
const DB_ENTRY: &str = "Database/jellyfin-rs.db";
const PENDING: &str = "restore-pending.json";
/// Marks our archives; upstream Jellyfin's can't be restored here.
const ENGINE: &str = "jellyfin-rs";

/// What to put in a backup (`BackupOptionsDto`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Options {
    pub metadata: bool,
    pub trickplay: bool,
    pub subtitles: bool,
    pub database: bool,
}

/// `manifest.json` as stored in the archive.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Manifest {
    server_version: String,
    backup_engine_version: String,
    date_created: DateTime<Utc>,
    database_tables: Vec<String>,
    options: Options,
    #[serde(default)]
    engine: String,
    /// Made by the nightly job (and so pruned by it).
    #[serde(default)]
    automatic: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("zip: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error(transparent)]
    Db(#[from] jf_db::DbError),
    #[error("not a jellyfin-rs backup: {0}")]
    NotOurs(String),
    #[error("a backup is already being made")]
    Busy,
}

/// The `BackupManifestDto` the API returns.
fn dto(m: &Manifest, path: &Path) -> Value {
    json!({
        "ServerVersion": m.server_version,
        "BackupEngineVersion": m.backup_engine_version,
        "DateCreated": m.date_created.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        "Path": path.to_string_lossy(),
        "Options": m.options,
    })
}

/// Makes, lists and restores backups. Cheap to clone.
#[derive(Clone)]
pub struct Backups {
    dir: PathBuf,
    data_dir: PathBuf,
    trickplay_dir: PathBuf,
    metadata_dir: PathBuf,
    /// Downloaded artwork, when kept outside `metadata_dir`.
    image_dir: Option<PathBuf>,
    /// Held while a backup is being made.
    busy: std::sync::Arc<tokio::sync::Mutex<()>>,
}

impl Backups {
    #[must_use]
    pub fn new(config: &Config) -> Self {
        Self {
            dir: config.backup_dir(),
            data_dir: config.data_dir.clone(),
            trickplay_dir: config.trickplay_dir(),
            metadata_dir: config.data_dir.join("metadata"),
            image_dir: separate_image_dir(config),
            busy: std::sync::Arc::default(),
        }
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The archive a client names, inside the backup folder whatever path
    /// it sends (upstream keeps only the file name too).
    #[must_use]
    pub fn resolve(&self, name: &str) -> Option<PathBuf> {
        let file = Path::new(name.trim()).file_name()?;
        Some(self.dir.join(file))
    }

    /// Make a backup now. Returns its manifest DTO.
    ///
    /// # Errors
    /// If the snapshot or the archive can't be written, or one is already
    /// being made.
    pub async fn create(
        &self,
        db: &Db,
        opts: Options,
        automatic: bool,
    ) -> Result<Value, BackupError> {
        let _guard = self.busy.try_lock().map_err(|_| BackupError::Busy)?;
        tokio::fs::create_dir_all(&self.dir).await?;
        let now = Utc::now();
        let mut stamp = now.with_timezone(&Local).format("%Y%m%d%H%M%S").to_string();
        let mut path = self.dir.join(format!("jellyfin-backup-{stamp}.zip"));
        // Two in one second: keep both.
        let mut n = 1;
        while path.exists() {
            stamp = format!("{}-{n}", now.with_timezone(&Local).format("%Y%m%d%H%M%S"));
            path = self.dir.join(format!("jellyfin-backup-{stamp}.zip"));
            n += 1;
        }
        let snapshot = self.dir.join(format!(".snapshot-{stamp}.db"));
        let _ = tokio::fs::remove_file(&snapshot).await;
        // Always the database: a backup without it restores nothing.
        let opts = Options {
            database: true,
            subtitles: false,
            ..opts
        };
        db.snapshot_to(&snapshot).await?;
        let manifest = Manifest {
            server_version: jf_core::COMPAT_API_VERSION.to_owned(),
            backup_engine_version: "0.2.0".to_owned(),
            date_created: now,
            database_tables: vec![ENGINE.to_owned()],
            options: opts,
            engine: ENGINE.to_owned(),
            automatic,
        };
        let dirs: Vec<(PathBuf, &'static str)> = [
            (opts.metadata, self.metadata_dir.clone(), "Data/metadata"),
            (
                opts.metadata && self.image_dir.is_some(),
                self.image_dir.clone().unwrap_or_default(),
                "Data/images",
            ),
            (opts.trickplay, self.trickplay_dir.clone(), "Data/trickplay"),
        ]
        .into_iter()
        .filter(|(on, _, _)| *on)
        .map(|(_, d, n)| (d, n))
        .collect();
        let tmp = path.with_extension("zip.part");
        let (snap, tmp2, m) = (snapshot.clone(), tmp.clone(), manifest.clone());
        let written = tokio::task::spawn_blocking(move || write_archive(&tmp2, &snap, &m, &dirs))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let _ = tokio::fs::remove_file(&snapshot).await;
        if let Err(e) = written {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e);
        }
        tokio::fs::rename(&tmp, &path).await?;
        tracing::info!(path = %path.display(), automatic, "backup made");
        Ok(dto(&manifest, &path))
    }

    /// Every backup in the folder, newest first.
    pub async fn list(&self) -> Vec<Value> {
        let dir = self.dir.clone();
        tokio::task::spawn_blocking(move || {
            let mut out: Vec<(Manifest, PathBuf)> = archives(&dir)
                .into_iter()
                .filter_map(|p| Some((read_manifest(&p).ok()?, p)))
                .collect();
            out.sort_by_key(|x| std::cmp::Reverse(x.0.date_created));
            out.iter().map(|(m, p)| dto(m, p)).collect()
        })
        .await
        .unwrap_or_default()
    }

    /// One archive's manifest; `None` if it has none.
    ///
    /// # Errors
    /// If the archive can't be read.
    pub async fn manifest(&self, path: &Path) -> Result<Option<Value>, BackupError> {
        let p = path.to_owned();
        let r = tokio::task::spawn_blocking(move || read_manifest(&p))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        match r {
            Ok(m) => Ok(Some(dto(&m, path))),
            Err(BackupError::Zip(zip::result::ZipError::FileNotFound)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Check an archive can be restored here and mark it to be restored at
    /// the next start.
    ///
    /// # Errors
    /// If it isn't one of ours or has no database.
    pub async fn schedule_restore(&self, path: &Path) -> Result<(), BackupError> {
        let p = path.to_owned();
        let m = tokio::task::spawn_blocking(move || -> Result<Manifest, BackupError> {
            let m = read_manifest(&p)?;
            if m.engine != ENGINE {
                return Err(BackupError::NotOurs(
                    "made by Jellyfin; only jellyfin-rs backups restore here".into(),
                ));
            }
            let f = std::fs::File::open(&p)?;
            let mut z = zip::ZipArchive::new(f)?;
            z.by_name(DB_ENTRY)
                .map_err(|_| BackupError::NotOurs("it holds no database".into()))?;
            Ok(m)
        })
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))??;
        let marker = json!({ "Archive": path.to_string_lossy(), "DateCreated": m.date_created });
        tokio::fs::write(self.data_dir.join(PENDING), marker.to_string()).await?;
        tracing::warn!(archive = %path.display(), "restore scheduled; the server stops so it can be applied at the next start");
        Ok(())
    }

    /// Delete nightly backups beyond the newest `keep`.
    pub async fn prune(&self, keep: usize) {
        let dir = self.dir.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let mut auto: Vec<(DateTime<Utc>, PathBuf)> = archives(&dir)
                .into_iter()
                .filter_map(|p| {
                    let m = read_manifest(&p).ok()?;
                    m.automatic.then_some((m.date_created, p))
                })
                .collect();
            auto.sort_by_key(|x| std::cmp::Reverse(x.0));
            for (_, p) in auto.into_iter().skip(keep.max(1)) {
                match std::fs::remove_file(&p) {
                    Ok(()) => tracing::info!(path = %p.display(), "old nightly backup deleted"),
                    Err(e) => {
                        tracing::warn!(path = %p.display(), error = %e, "deleting old backup")
                    }
                }
            }
        })
        .await;
    }

    /// Make a database backup every night at `hour` (local time), keeping
    /// the newest `keep`.
    pub fn spawn_nightly(self, db: Db, hour: u32, keep: usize) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(until_next(Local::now(), hour)).await;
                match self.create(&db, Options::default(), true).await {
                    Ok(_) => self.prune(keep).await,
                    Err(e) => tracing::error!(error = %e, "nightly backup failed"),
                }
                // Past the hour, so the next sleep runs to tomorrow.
                tokio::time::sleep(std::time::Duration::from_secs(90)).await;
            }
        })
    }
}

/// `[metadata] image_dir` when it isn't inside `<data_dir>/metadata` (the
/// metadata option backs up both).
fn separate_image_dir(config: &Config) -> Option<PathBuf> {
    let images = config.image_dir();
    (!images.starts_with(config.data_dir.join("metadata"))).then_some(images)
}

/// Time from `now` to the next `hour`:00.
fn until_next(now: DateTime<Local>, hour: u32) -> std::time::Duration {
    let hour = hour.min(23);
    let today = now
        .date_naive()
        .and_hms_opt(hour, 0, 0)
        .and_then(|t| t.and_local_timezone(Local).earliest());
    let next = match today {
        Some(t) if t > now => t,
        _ => (now.date_naive() + chrono::Days::new(1))
            .and_hms_opt(hour, 0, 0)
            .and_then(|t| t.and_local_timezone(Local).earliest())
            .unwrap_or(now + chrono::Duration::days(1)),
    };
    (next - now)
        .to_std()
        .unwrap_or(std::time::Duration::from_secs(3600))
}

fn archives(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")))
                .collect()
        })
        .unwrap_or_default()
}

fn read_manifest(path: &Path) -> Result<Manifest, BackupError> {
    let f = std::fs::File::open(path)?;
    let mut z = zip::ZipArchive::new(f)?;
    let mut entry = z.by_name(MANIFEST)?;
    let mut s = String::new();
    entry.read_to_string(&mut s)?;
    serde_json::from_str(&s).map_err(|e| BackupError::NotOurs(format!("manifest: {e}")))
}

fn write_archive(
    path: &Path,
    snapshot: &Path,
    manifest: &Manifest,
    dirs: &[(PathBuf, &str)],
) -> Result<(), BackupError> {
    use zip::write::SimpleFileOptions;
    let f = std::fs::File::create(path)?;
    let mut z = zip::ZipWriter::new(std::io::BufWriter::new(f));
    let deflate = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    // JPEGs don't shrink; store them.
    let stored = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .large_file(true);
    z.start_file(DB_ENTRY, deflate)?;
    std::io::copy(&mut std::fs::File::open(snapshot)?, &mut z)?;
    for (dir, name) in dirs {
        let mut stack = vec![dir.clone()];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                let Ok(ft) = e.file_type() else { continue };
                if ft.is_dir() {
                    // The generator's scratch space.
                    if p.file_name().is_some_and(|n| n == ".work") {
                        continue;
                    }
                    stack.push(p);
                } else if ft.is_file() {
                    let Ok(rel) = p.strip_prefix(dir) else {
                        continue;
                    };
                    let entry = format!("{name}/{}", rel.to_string_lossy());
                    let jpeg = p.extension().is_some_and(|x| {
                        x.eq_ignore_ascii_case("jpg") || x.eq_ignore_ascii_case("jpeg")
                    });
                    z.start_file(entry, if jpeg { stored } else { deflate })?;
                    std::io::copy(&mut std::fs::File::open(&p)?, &mut z)?;
                }
            }
        }
    }
    z.start_file(MANIFEST, deflate)?;
    z.write_all(
        serde_json::to_string(manifest)
            .unwrap_or_default()
            .as_bytes(),
    )?;
    z.finish()?.flush()?;
    Ok(())
}

/// Apply a restore scheduled before the last stop. Call before the
/// database is opened. A failed restore leaves the current database in
/// place and is not tried again.
pub fn apply_pending_restore(config: &Config) {
    let marker = config.data_dir.join(PENDING);
    let Ok(text) = std::fs::read_to_string(&marker) else {
        return;
    };
    let _ = std::fs::remove_file(&marker);
    let archive = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v["Archive"].as_str().map(PathBuf::from));
    let Some(archive) = archive else {
        tracing::error!("restore marker unreadable; nothing restored");
        return;
    };
    match restore(config, &archive) {
        Ok(()) => tracing::warn!(archive = %archive.display(), "backup restored"),
        Err(e) => {
            tracing::error!(archive = %archive.display(), error = %e, "restore failed; the current database stays")
        }
    }
}

fn restore(config: &Config, archive: &Path) -> Result<(), BackupError> {
    let f = std::fs::File::open(archive)?;
    let mut z = zip::ZipArchive::new(f)?;
    let db = config.database_path();
    let incoming = db.with_extension("db.restoring");
    {
        let mut entry = z.by_name(DB_ENTRY)?;
        let mut out = std::fs::File::create(&incoming)?;
        std::io::copy(&mut entry, &mut out)?;
        out.sync_all()?;
    }
    let before = db.with_extension("db.before-restore");
    if db.exists() {
        std::fs::rename(&db, &before)?;
    }
    for ext in ["db-wal", "db-shm"] {
        let side = db.with_extension(ext);
        if side.exists() {
            let _ = std::fs::rename(
                &side,
                before.with_extension(format!("before-restore-{ext}")),
            );
        }
    }
    std::fs::rename(&incoming, &db)?;
    // Metadata and trickplay files, over what is there.
    let roots = [
        ("Data/metadata/", config.data_dir.join("metadata")),
        ("Data/trickplay/", config.trickplay_dir()),
        ("Data/images/", config.image_dir()),
    ];
    for i in 0..z.len() {
        let mut entry = z.by_index(i)?;
        let Some(name) = entry.enclosed_name() else {
            continue;
        };
        let name = name.to_string_lossy().replace('\\', "/");
        for (prefix, root) in &roots {
            if let Some(rest) = name.strip_prefix(prefix)
                && !rest.is_empty()
                && !entry.is_dir()
            {
                let target = root.join(rest);
                if let Some(p) = target.parent() {
                    std::fs::create_dir_all(p)?;
                }
                let mut out = std::fs::File::create(&target)?;
                std::io::copy(&mut entry, &mut out)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn backup_list_restore() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config {
            data_dir: dir.path().join("data"),
            ..Config::default()
        };
        // Artwork kept outside the data folder.
        config.metadata.image_dir = Some(dir.path().join("art"));
        let cover = dir.path().join("art/ab/cover.jpg");
        std::fs::create_dir_all(cover.parent().unwrap()).unwrap();
        std::fs::write(&cover, b"cover").unwrap();
        let db = Db::open(&config.database_path()).await.unwrap();
        db.create_user("alice", Some("pw"), &json!({}), &json!({}))
            .await
            .unwrap();
        // A trickplay tile to carry along.
        let tile = config.trickplay_dir().join("ab/x/320 - 10x10/0.jpg");
        std::fs::create_dir_all(tile.parent().unwrap()).unwrap();
        std::fs::write(&tile, b"jpeg").unwrap();
        let work = config.trickplay_dir().join(".work/y/0.jpg");
        std::fs::create_dir_all(work.parent().unwrap()).unwrap();
        std::fs::write(&work, b"half").unwrap();

        let b = Backups::new(&config);
        let made = b
            .create(
                &db,
                Options {
                    trickplay: true,
                    metadata: true,
                    ..Options::default()
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(made["Options"]["Database"], true);
        assert_eq!(made["Options"]["Trickplay"], true);
        let list = b.list().await;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["Path"], made["Path"]);
        let path = b.resolve(made["Path"].as_str().unwrap()).unwrap();
        assert!(b.manifest(&path).await.unwrap().is_some());
        // No snapshot left behind.
        let names: Vec<_> = std::fs::read_dir(b.dir())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");

        // Changes after the backup are undone by the restore.
        db.create_user("bob", Some("pw"), &json!({}), &json!({}))
            .await
            .unwrap();
        std::fs::remove_file(&tile).unwrap();
        std::fs::remove_file(&cover).unwrap();
        b.schedule_restore(&path).await.unwrap();
        db.close().await;
        apply_pending_restore(&config);
        assert!(!config.data_dir.join(PENDING).exists());
        let db = Db::open(&config.database_path()).await.unwrap();
        assert!(db.user_by_name("alice").await.unwrap().is_some());
        assert!(db.user_by_name("bob").await.unwrap().is_none());
        assert_eq!(std::fs::read(&tile).unwrap(), b"jpeg");
        assert_eq!(std::fs::read(&cover).unwrap(), b"cover");
        assert!(
            config
                .data_dir
                .join("jellyfin-rs.db.before-restore")
                .exists()
        );
    }

    #[tokio::test]
    async fn nightly_pruning_keeps_manual_ones() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().join("data"),
            ..Config::default()
        };
        let db = Db::open(&config.database_path()).await.unwrap();
        let b = Backups::new(&config);
        b.create(&db, Options::default(), false).await.unwrap();
        for _ in 0..3 {
            b.create(&db, Options::default(), true).await.unwrap();
        }
        b.prune(2).await;
        assert_eq!(b.list().await.len(), 3);
    }

    #[test]
    fn next_run() {
        let now = Local::now();
        let d = until_next(now, 4);
        assert!(d <= std::time::Duration::from_secs(24 * 3600 + 3600));
        assert!(d > std::time::Duration::ZERO);
    }

    #[test]
    fn names_stay_in_the_folder() {
        let b = Backups::new(&Config {
            data_dir: "/data".into(),
            ..Config::default()
        });
        assert_eq!(
            b.resolve("../../etc/passwd").unwrap(),
            Path::new("/data/backups/passwd")
        );
        assert_eq!(
            b.resolve("/data/backups/jellyfin-backup-1.zip").unwrap(),
            Path::new("/data/backups/jellyfin-backup-1.zip")
        );
    }
}
