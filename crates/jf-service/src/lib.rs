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
//! 5. **Remote metadata** (when providers are configured): TMDB,
//!    MusicBrainz and friends for items never looked up, filling only what
//!    the earlier passes and the Jellyfin import left empty.

mod listenbrainz;
mod local;
mod personal_mixes;
mod recommend;

pub use listenbrainz::{ListenBrainzReport, refresh_listenbrainz};
pub use personal_mixes::{Listener, PersonalMixReport, refresh_personal_mixes};
pub use recommend::{RecommendError, Recommender};
pub mod identify;
pub mod music;
mod remote;

pub use identify::{ProvidedImage, SearchInfo, SearchKind, SearchResult, image_providers};
pub use remote::{ImagePolicy, RemoteCounts};

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jf_core::id::JfId;
use jf_db::RemoteMode;
use jf_db::{Db, DbError, LibraryRecord, ScanStats};
use jf_library::{CollectionType, Library, ScanError};
use jf_media::Prober;
use jf_providers::Providers;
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
    #[error("a metadata service refused its credentials")]
    Unauthorized,
}

/// Longest a library refresh spends on internet lookups before leaving the
/// rest for the next refresh.
const REMOTE_PASS_BUDGET: Duration = Duration::from_secs(20 * 60);

pub(crate) fn pass_error(e: remote::PassError) -> RefreshError {
    match e {
        remote::PassError::Db(e) => RefreshError::Db(e),
        remote::PassError::Unauthorized => RefreshError::Unauthorized,
    }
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
    /// Internet metadata lookups.
    pub remote: RemoteCounts,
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
    providers: Option<Providers>,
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
            providers: None,
            music: MusicOptions::default(),
            running: Arc::new(Mutex::new(HashSet::new())),
            events: broadcast::channel(64).0,
        }
    }

    /// The configured metadata services, if internet metadata is on.
    #[must_use]
    pub fn providers(&self) -> Option<&Providers> {
        self.providers.as_ref()
    }

    /// Look up internet metadata after each refresh.
    #[must_use]
    pub fn with_providers(mut self, providers: Option<Providers>) -> Self {
        self.providers = providers;
        self
    }

    /// Look up internet metadata for one item now, whatever its lookup
    /// state. With [`RemoteMode::ReplaceAll`], overwrite every unlocked
    /// field (Jellyfin's "Replace all metadata"). Returns `None` when no
    /// providers are configured or the item doesn't exist.
    ///
    /// # Errors
    /// If the database fails or a provider refuses its credentials.
    pub async fn refresh_item_remote(
        &self,
        id: JfId,
        mode: RemoteMode,
    ) -> Result<Option<RemoteCounts>, RefreshError> {
        let Some(providers) = &self.providers else {
            return Ok(None);
        };
        let Some(target) = self.db.remote_target(id).await? else {
            return Ok(None);
        };
        let remote = self.remote(providers, mode).await?;
        remote.one(&target).await.map(Some).map_err(pass_error)
    }

    /// [`Self::refresh_item_remote`] for several items at once, so a
    /// series' seasons and episodes share each season lookup. Returns
    /// `None` when no providers are configured.
    ///
    /// # Errors
    /// If the database fails or a provider refuses its credentials.
    pub async fn refresh_items_remote(
        &self,
        ids: &[JfId],
        mode: RemoteMode,
    ) -> Result<Option<RemoteCounts>, RefreshError> {
        self.refresh_items_remote_with(ids, Some(mode), ImagePolicy::FillMissing)
            .await
    }

    /// [`Self::refresh_items_remote`], choosing what happens to metadata
    /// (`None` leaves it as it is) and to artwork.
    ///
    /// # Errors
    /// If the database fails or a provider refuses its credentials.
    pub async fn refresh_items_remote_with(
        &self,
        ids: &[JfId],
        mode: Option<RemoteMode>,
        images: ImagePolicy,
    ) -> Result<Option<RemoteCounts>, RefreshError> {
        let Some(providers) = &self.providers else {
            return Ok(None);
        };
        let mut targets = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(t) = self.db.remote_target(*id).await? {
                targets.push(t);
            }
        }
        let mut remote = self
            .remote(providers, mode.unwrap_or(RemoteMode::FillMissing))
            .await?;
        remote.metadata = mode.is_some();
        remote.images = images;
        let mut counts = RemoteCounts::default();
        remote.run(targets, &mut counts).await.map_err(pass_error)?;
        Ok(Some(counts))
    }

    pub(crate) async fn remote<'a>(
        &'a self,
        providers: &'a Providers,
        mode: RemoteMode,
    ) -> Result<remote::Remote<'a>, RefreshError> {
        let settings = self.db.server_settings("Jellyfin").await?;
        Ok(remote::Remote {
            db: &self.db,
            providers,
            locale: remote::locale(
                &settings.preferred_metadata_language,
                &settings.metadata_country_code,
            ),
            mode,
            metadata: true,
            images: remote::ImagePolicy::FillMissing,
            deadline: None,
        })
    }

    async fn remote_pass(
        &self,
        library_id: JfId,
        collection_type: &str,
    ) -> Result<RemoteCounts, RefreshError> {
        let mut counts = RemoteCounts::default();
        let Some(providers) = &self.providers else {
            return Ok(counts);
        };
        let mut remote = self.remote(providers, RemoteMode::FillMissing).await?;
        remote.deadline = Some(tokio::time::Instant::now() + REMOTE_PASS_BUDGET);
        let targets = self
            .db
            .remote_targets(Some(library_id), remote::kinds_for(collection_type))
            .await?;
        let mut result = remote.run(targets, &mut counts).await;
        // Artists known only from tags belong to no library; look them up
        // after any music library.
        if result.is_ok() && collection_type == "music" {
            let artists = self
                .db
                .remote_targets(None, &[jf_core::item::ItemKind::MusicArtist])
                .await?;
            result = remote.run(artists, &mut counts).await;
        }
        match result {
            Ok(()) => Ok(counts),
            // A refused key stops the lookups, not the refresh: the scan and
            // local metadata are already saved, and lookups resume once the
            // key is fixed.
            Err(remote::PassError::Unauthorized) => {
                tracing::error!(
                    "a metadata service refused its API key; check [metadata] in the config"
                );
                Ok(counts)
            }
            Err(e) => Err(pass_error(e)),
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

    /// Refresh every library, one after another, video before music (a
    /// large music library takes hours to probe the first time, and must
    /// not hold up shows). Failures are logged and the next library still
    /// runs.
    pub async fn refresh_all(&self) -> Vec<(JfId, Result<RefreshReport, RefreshError>)> {
        self.refresh_all_with(|| false, |_| {}).await
    }

    /// [`Self::refresh_all`], asking `stop` before each library (the
    /// dashboard's stop button) and reporting the share done (0 to 100)
    /// after each.
    pub async fn refresh_all_with(
        &self,
        stop: impl Fn() -> bool,
        progress: impl Fn(f64),
    ) -> Vec<(JfId, Result<RefreshReport, RefreshError>)> {
        let mut libs = match self.db.libraries().await {
            Ok(l) => l,
            Err(e) => {
                tracing::error!(error = %e, "listing libraries");
                return Vec::new();
            }
        };
        libs.sort_by_key(|l| refresh_order(l.collection_type.as_deref()));
        let mut out = Vec::new();
        let total = libs.len().max(1) as f64;
        for (i, lib) in libs.into_iter().enumerate() {
            if stop() {
                break;
            }
            let r = self.refresh_library(lib.id).await;
            out.push((lib.id, r));
            progress((i + 1) as f64 * 100.0 / total);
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

    /// Scan and read local metadata, leaving probing and internet lookups
    /// for later (used by the importer, where probing thousands of files
    /// would hold it up, and whose items must not be looked up before
    /// their Jellyfin metadata is in).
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
                remote_updated = r.remote.updated,
                remote_not_found = r.remote.not_found,
                remote_failed = r.remote.failed,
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
        // Jellyfin's Collections library holds no files of its own: its
        // collections are kept in the database, so there is nothing to scan.
        if ct == "boxsets" {
            return Ok(RefreshReport::default());
        }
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
        // Internet lookups wait for a full refresh: the importer scans first
        // and only then marks the items it brought metadata for.
        let remote = if probe {
            let r = self.remote_pass(record.id, ct).await?;
            updated.extend(r.updated_ids.iter().copied());
            r
        } else {
            RemoteCounts::default()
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
            remote,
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

    /// Probe one item now and store what was found, for playback of an
    /// item the background refresh hasn't reached yet. Returns whether
    /// media info was stored.
    ///
    /// # Errors
    /// If the database fails.
    pub async fn probe_now(&self, id: JfId) -> Result<bool, RefreshError> {
        let Some(t) = self.db.probe_target(id).await? else {
            return Ok(false);
        };
        match self.prober.probe(std::path::Path::new(&t.path)).await {
            Ok(info) => {
                self.db
                    .set_media_info(id, &info, t.file_modified_at.as_deref())
                    .await?;
                Ok(true)
            }
            Err(e) => {
                tracing::warn!(path = %t.path, error = %e, "probe before playback failed");
                self.db
                    .mark_probe_failed(id, t.file_modified_at.as_deref())
                    .await?;
                Ok(false)
            }
        }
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

/// Where a library comes in a full refresh: shows first (often never
/// probed after an import), music (slowest to probe) last.
fn refresh_order(collection_type: Option<&str>) -> u8 {
    match collection_type.map(str::to_ascii_lowercase).as_deref() {
        Some("tvshows") => 0,
        Some("movies") => 1,
        Some("music") => 3,
        _ => 2,
    }
}

#[cfg(test)]
mod order_tests {
    #[test]
    fn shows_first_music_last() {
        let mut libs = vec![Some("music"), None, Some("movies"), Some("tvshows")];
        libs.sort_by_key(|c| super::refresh_order(*c));
        assert_eq!(libs, [Some("tvshows"), Some("movies"), None, Some("music")]);
    }
}
