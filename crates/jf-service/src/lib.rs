//! Background work: scanning libraries and refreshing what is known about
//! their items.
//!
//! A library refresh runs in three passes:
//! 1. **Scan** the folders into the item tree (`jf-library`), refusing to
//!    touch the database when a folder is missing or unreadable.
//! 2. **Local metadata**: NFO files and images next to the media, re-read
//!    only for items whose files changed.
//! 3. **Music** (music libraries only): tags, lyrics files, album
//!    roll-ups and embedded cover art; see [`music`].
//! 4. **Probe** new or changed media files with ffprobe for their streams,
//!    chapters and runtime. Tracks whose tags were read are skipped.

mod local;
mod recommend;

pub use recommend::{RecommendError, Recommender};
pub mod music;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jf_core::id::JfId;
use jf_db::{Db, DbError, LibraryRecord, ScanStats};
use jf_library::{CollectionType, Library, ScanError};
use jf_media::Prober;
pub use music::{MusicOptions, MusicReport};
use tokio::sync::broadcast;

/// Why a refresh did not run or stopped.
#[derive(Debug, thiserror::Error)]
pub enum RefreshError {
    #[error("no library with id {0}")]
    NotFound(JfId),
    #[error("library {0} is already being scanned")]
    AlreadyRunning(JfId),
    #[error("library type {0:?} is not supported yet")]
    Unsupported(String),
    #[error("scan refused: {0}")]
    Scan(ScanError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("scan task failed: {0}")]
    Task(String),
}

/// What a refresh did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshReport {
    pub scan: ScanStats,
    /// Items whose NFO or images were read again.
    pub local_updated: usize,
    pub music: MusicReport,
    pub probed: usize,
    pub probe_failed: usize,
    /// Items whose metadata or streams changed (not counting added ones).
    pub updated_ids: Vec<JfId>,
}

/// What other parts of the server hear about refreshes, through
/// [`Refresher::subscribe`].
#[derive(Debug, Clone)]
pub enum RefreshEvent {
    /// A library refresh began.
    Started { library: JfId },
    /// A library refresh finished; the ids say what changed.
    Finished {
        library: JfId,
        added: Vec<JfId>,
        updated: Vec<JfId>,
        removed: Vec<JfId>,
    },
    /// A library refresh failed; nothing was removed.
    Failed { library: JfId },
}

/// Runs library refreshes, one at a time per library. Cheap to clone.
#[derive(Clone)]
pub struct Refresher {
    db: Db,
    prober: Prober,
    music: MusicOptions,
    running: Arc<Mutex<HashSet<JfId>>>,
    events: broadcast::Sender<RefreshEvent>,
}

/// Removes a library from the running set when its refresh ends.
struct RunGuard {
    running: Arc<Mutex<HashSet<JfId>>>,
    id: JfId,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        if let Ok(mut r) = self.running.lock() {
            r.remove(&self.id);
        }
    }
}

impl Refresher {
    #[must_use]
    pub fn new(db: Db, prober: Prober) -> Self {
        Self {
            db,
            prober,
            music: MusicOptions::default(),
            running: Arc::new(Mutex::new(HashSet::new())),
            events: broadcast::channel(64).0,
        }
    }

    /// Hear about refreshes as they start and finish. A slow listener
    /// misses events rather than holding refreshes up.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<RefreshEvent> {
        self.events.subscribe()
    }

    /// Use these settings for music libraries.
    #[must_use]
    pub fn with_music(mut self, music: MusicOptions) -> Self {
        self.music = music;
        self
    }

    /// Whether a library is being refreshed now.
    #[must_use]
    pub fn is_running(&self, id: JfId) -> bool {
        self.running.lock().is_ok_and(|r| r.contains(&id))
    }

    /// Whether any library is being refreshed now.
    #[must_use]
    pub fn any_running(&self) -> bool {
        self.running.lock().is_ok_and(|r| !r.is_empty())
    }

    /// Refresh every library, one after another. Failures are logged and
    /// the next library still runs.
    pub async fn refresh_all(&self) -> Vec<(JfId, Result<RefreshReport, RefreshError>)> {
        let libs = match self.db.libraries().await {
            Ok(l) => l,
            Err(e) => {
                tracing::error!(error = %e, "listing libraries");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for lib in libs {
            let r = self.refresh_library(lib.id).await;
            out.push((lib.id, r));
        }
        out
    }

    /// Scan a library and refresh its items' metadata.
    ///
    /// # Errors
    /// If the library doesn't exist, is already being refreshed, can't be
    /// scanned safely, or the database fails.
    pub async fn refresh_library(&self, id: JfId) -> Result<RefreshReport, RefreshError> {
        self.refresh(id, true).await
    }

    /// Scan and read local metadata, leaving probing for later (used by
    /// the importer, where probing thousands of files would hold it up).
    ///
    /// # Errors
    /// As [`Self::refresh_library`].
    pub async fn scan_library(&self, id: JfId) -> Result<RefreshReport, RefreshError> {
        self.refresh(id, false).await
    }

    async fn refresh(&self, id: JfId, probe: bool) -> Result<RefreshReport, RefreshError> {
        let _guard = {
            let mut r = self
                .running
                .lock()
                .map_err(|e| RefreshError::Task(e.to_string()))?;
            if !r.insert(id) {
                return Err(RefreshError::AlreadyRunning(id));
            }
            RunGuard {
                running: self.running.clone(),
                id,
            }
        };
        let record = self
            .db
            .library(id)
            .await?
            .ok_or(RefreshError::NotFound(id))?;
        let _ = self.events.send(RefreshEvent::Started { library: id });
        let result = self.run(&record, probe).await;
        let _ = self.events.send(match &result {
            Ok(r) => RefreshEvent::Finished {
                library: id,
                added: r.scan.added_ids.clone(),
                updated: r.updated_ids.clone(),
                removed: r.scan.removed_ids.clone(),
            },
            Err(_) => RefreshEvent::Failed { library: id },
        });
        match &result {
            Ok(r) => tracing::info!(
                library = %record.name,
                added = r.scan.added,
                updated = r.scan.updated,
                removed = r.scan.removed,
                local = r.local_updated,
                tags_read = r.music.tags_read,
                albums = r.music.albums_rolled_up,
                probed = r.probed,
                probe_failed = r.probe_failed,
                "library refreshed"
            ),
            Err(e) => tracing::warn!(library = %record.name, error = %e, "library refresh failed"),
        }
        result
    }

    async fn run(
        &self,
        record: &LibraryRecord,
        probe: bool,
    ) -> Result<RefreshReport, RefreshError> {
        let ct = record.collection_type.as_deref().unwrap_or("");
        let collection_type =
            CollectionType::parse(ct).ok_or_else(|| RefreshError::Unsupported(ct.to_owned()))?;
        let library = Library {
            id: record.id,
            collection_type,
            paths: record.paths.clone(),
        };

        let items = tokio::task::spawn_blocking(move || jf_library::scan(&library))
            .await
            .map_err(|e| RefreshError::Task(e.to_string()))?
            .map_err(RefreshError::Scan)?;
        let scan = self.db.apply_scan(record.id, &items).await?;
        drop(items);

        let is_music = collection_type == CollectionType::Music;
        // Playlist entries follow files whose item ids changed.
        let relinked = self.db.relink_playlist_entries().await?;
        if relinked > 0 {
            tracing::info!(entries = relinked, "playlist entries relinked by path");
        }
        let mut updated = self.local_pass(record.id, is_music).await?;
        let local_updated = updated.len();
        let music = if is_music {
            let (report, ids) = music::music_pass(&self.db, &self.music, record).await?;
            updated.extend(ids);
            report
        } else {
            MusicReport::default()
        };
        let (probed, probe_failed) = if probe {
            let (ids, failed) = self.probe_pass(record.id).await?;
            let n = ids.len();
            updated.extend(ids);
            (n, failed)
        } else {
            (0, 0)
        };
        let added: HashSet<JfId> = scan.added_ids.iter().copied().collect();
        let mut seen = HashSet::new();
        updated.retain(|id| !added.contains(id) && seen.insert(*id));
        Ok(RefreshReport {
            scan,
            local_updated,
            music,
            probed,
            probe_failed,
            updated_ids: updated,
        })
    }

    async fn local_pass(
        &self,
        library_id: JfId,
        is_music: bool,
    ) -> Result<Vec<JfId>, RefreshError> {
        let mut targets = self.db.refresh_targets(library_id).await?;
        if is_music {
            // Tracks have no NFO files or images of their own; looking
            // would list the album folder once per track.
            targets.retain(|t| t.kind != jf_core::item::ItemKind::Audio);
        }
        let found = tokio::task::spawn_blocking(move || local::local_pass(&targets))
            .await
            .map_err(|e| RefreshError::Task(e.to_string()))?;
        for r in &found {
            match &r.metadata {
                Some(m) => {
                    self.db
                        .apply_local_metadata(r.id, m, Some(&r.fingerprint))
                        .await?
                }
                None => self.db.set_local_fingerprint(r.id, &r.fingerprint).await?,
            }
            self.db.replace_images(r.id, "local", &r.images).await?;
        }
        Ok(found.iter().map(|r| r.id).collect())
    }

    async fn probe_pass(&self, library_id: JfId) -> Result<(Vec<JfId>, usize), RefreshError> {
        let targets = self.db.items_needing_probe(library_id).await?;
        let mut set = tokio::task::JoinSet::new();
        for t in targets {
            let prober = self.prober.clone();
            set.spawn(async move {
                let r = prober.probe(std::path::Path::new(&t.path)).await;
                (t, r)
            });
        }
        let (mut ok, mut failed) = (Vec::new(), 0);
        while let Some(joined) = set.join_next().await {
            let (t, r) = joined.map_err(|e| RefreshError::Task(e.to_string()))?;
            let Ok(id) = t.id.parse::<JfId>() else {
                continue;
            };
            match r {
                Ok(info) => {
                    self.db
                        .set_media_info(id, &info, t.file_modified_at.as_deref())
                        .await?;
                    ok.push(id);
                }
                Err(e) => {
                    tracing::warn!(path = %t.path, error = %e, "probe failed");
                    self.db
                        .mark_probe_failed(id, t.file_modified_at.as_deref())
                        .await?;
                    failed += 1;
                }
            }
        }
        Ok((ok, failed))
    }

    /// Refresh all libraries now and then every `interval`, until the
    /// returned task is aborted.
    #[must_use]
    pub fn spawn_periodic(&self, interval: Duration) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                this.refresh_all().await;
            }
        })
    }
}
