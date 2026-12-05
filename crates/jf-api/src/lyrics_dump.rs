//! The local LRCLIB database dump (`[lrclib_dump]` in the config): which
//! one is open, and the "Refresh LRCLIB lyrics database" task that
//! downloads, unpacks and indexes a newer one, then matches every track
//! that still has no lyrics against it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use jf_core::config::Config;
use jf_music::lrclib_dump::{self as dump, Dump};
use tokio::sync::RwLock;

use crate::tasks::Ctx;

/// The open dump, if any. Cheap to clone.
#[derive(Clone, Default)]
pub struct LyricsDump {
    inner: Arc<RwLock<Option<Dump>>>,
}

impl LyricsDump {
    /// Open the dump in the configured directory, if there is one.
    pub async fn open(config: &Config) -> Self {
        let this = Self::default();
        let Some(dir) = &config.lrclib_dump.dir else {
            return this;
        };
        match dump::current(dir) {
            Some(path) => match Dump::open(&path).await {
                Ok(d) => {
                    tracing::info!(path = %path.display(), "LRCLIB dump open");
                    *this.inner.write().await = Some(d);
                }
                Err(e) => tracing::warn!(error = %e, "LRCLIB dump not usable"),
            },
            None => tracing::info!(
                dir = %dir.display(),
                "no LRCLIB dump yet; the \"Refresh LRCLIB lyrics database\" task downloads one"
            ),
        }
        this
    }

    /// The open dump (a cheap handle).
    pub async fn get(&self) -> Option<Dump> {
        self.inner.read().await.clone()
    }

    /// Put `new` in place, closing the one it replaces.
    async fn replace(&self, new: Option<Dump>) {
        let old = std::mem::replace(&mut *self.inner.write().await, new);
        if let Some(old) = old {
            old.close().await;
        }
    }
}

/// Share of the task's progress bar for each step.
const DOWNLOAD: (f64, f64) = (0.0, 60.0);
const UNPACK: (f64, f64) = (60.0, 90.0);

fn step(ctx: &Ctx, (from, to): (f64, f64), fraction: f64) {
    ctx.report_progress(from + (to - from) * fraction.clamp(0.0, 1.0));
}

/// "Refresh LRCLIB lyrics database".
pub async fn run_refresh(ctx: &Ctx) -> Result<(), String> {
    let s = &ctx.state;
    let cfg = &s.config.lrclib_dump;
    let Some(dir) = cfg.dir.clone() else {
        tracing::info!("no [lrclib_dump] dir in the config; nothing to do");
        return Ok(());
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;

    // 1. A newer published dump: download and unpack it beside the old one.
    let mut latest_key = None;
    if cfg.auto_download {
        match fetch_newer(ctx, &dir).await {
            Ok(key) => latest_key = key,
            Err(dump::Error::Cancelled) => return Ok(()),
            // Keep using the dump there is, if there is one.
            Err(e) if dump::current(&dir).is_some() => {
                tracing::warn!(error = %e, "newer LRCLIB dump not fetched; keeping the current one");
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    if ctx.cancelled() {
        return Ok(());
    }

    // 2. Open the newest unpacked dump (ours or one put there by hand),
    //    indexed for lookups.
    let Some(path) = dump::current(&dir) else {
        return Err(format!(
            "no LRCLIB dump in {} (turn on auto_download, or unpack one there)",
            dir.display()
        ));
    };
    step(ctx, UNPACK, 1.0);
    let open = s.lyrics_dump.get().await;
    let changed = match &open {
        Some(d) => d.path() != path || !d.indexed().await,
        None => true,
    };
    if changed {
        // Closed while it is indexed: an open read-only handle must not
        // see the file change under it.
        if open.as_ref().is_some_and(|d| d.path() == path) {
            s.lyrics_dump.replace(None).await;
        }
        dump::prepare(&path).await.map_err(|e| e.to_string())?;
        let d = Dump::open(&path).await.map_err(|e| e.to_string())?;
        s.lyrics_dump.replace(Some(d)).await;
        tracing::info!(path = %path.display(), "LRCLIB dump in use");
    }
    match dump::remove_others(&dir, &path, latest_key.as_deref()) {
        Ok(0) => {}
        Ok(freed) => tracing::info!(freed_bytes = freed, "old LRCLIB dump files removed"),
        Err(e) => tracing::warn!(error = %e, "removing old LRCLIB dump files"),
    }

    // 3. Match the library against it.
    if changed {
        ctx.report_progress(0.0);
        crate::library_jobs::run_missing_lyrics(ctx).await?;
    }
    Ok(())
}

/// Download and unpack the newest published dump into `dir` unless it is
/// there already. Returns its file name.
async fn fetch_newer(ctx: &Ctx, dir: &std::path::Path) -> Result<Option<String>, dump::Error> {
    let cfg = &ctx.state.config.lrclib_dump;
    let http = dump::http_client()?;
    let Some(latest) = dump::latest(&http, &cfg.list_url).await? else {
        tracing::warn!("no LRCLIB dumps listed");
        return Ok(None);
    };
    let unpacked = dir.join(latest.unpacked_name());
    let current = dump::current(dir);
    if current
        .as_ref()
        .is_some_and(|c| c.file_name() >= unpacked.file_name())
    {
        return Ok(Some(latest.key));
    }
    tracing::info!(
        file = %latest.key,
        gigabytes = latest.size / 1_000_000_000,
        "downloading LRCLIB dump"
    );
    let cancelled = || ctx.cancelled();
    let last = AtomicU64::new(0);
    let progress = |f: f64| {
        step(ctx, DOWNLOAD, f);
        // A log line every 5%, for `docker logs`.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let pct = (f * 20.0) as u64;
        if last.swap(pct, Ordering::Relaxed) != pct {
            tracing::info!(percent = pct * 5, "LRCLIB dump download");
        }
    };
    let gz = dump::download(
        &http,
        &cfg.download_url,
        &latest,
        dir,
        &progress,
        &cancelled,
    )
    .await?;

    tracing::info!(file = %latest.key, "unpacking LRCLIB dump");
    let progress = Arc::new(AtomicU64::new(0));
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let job = {
        let (gz, out) = (gz.clone(), unpacked.clone());
        let (progress, cancel) = (progress.clone(), cancel.clone());
        tokio::task::spawn_blocking(move || {
            dump::unpack(
                &gz,
                &out,
                &|f| progress.store(f.to_bits(), Ordering::Relaxed),
                &|| cancel.load(Ordering::Relaxed),
            )
        })
    };
    tokio::pin!(job);
    let result = loop {
        tokio::select! {
            r = &mut job => break r,
            () = tokio::time::sleep(std::time::Duration::from_secs(2)) => {
                step(ctx, UNPACK, f64::from_bits(progress.load(Ordering::Relaxed)));
                if ctx.cancelled() {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
        }
    };
    result.map_err(|e| dump::Error::Invalid(e.to_string()))??;
    // The download isn't needed once unpacked.
    if let Err(e) = std::fs::remove_file(&gz) {
        tracing::warn!(error = %e, "removing the downloaded LRCLIB dump");
    }
    Ok(Some(latest.key))
}
