//! Drop-in migration from Jellyfin 10.11+ (and its forks): users with their
//! passwords and logged-in devices, API keys, libraries, item metadata and
//! images, watch history, favourites, display preferences, intro/credit
//! segments and Playback Reporting history.
//!
//! Item ids match without translation: both servers derive them from the
//! item's type and path, so when the media is mounted at the same path the
//! old ids are the new ones. History for items that can't be found is kept
//! anyway and attaches when the item appears (music, before its scanner
//! lands, works this way).
//!
//! The old databases are opened read-only and never changed.

mod old;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{Db, ImageRecord, ImportedSession, MetadataUpdate, UserData};
use jf_service::Refresher;
use serde_json::{Value, json};

use old::OldImage;
pub use old::OldServer;

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("the target database already has users; import into a fresh database")]
    NotEmpty,
    #[error("reading the old database: {0}")]
    Old(#[from] sqlx::Error),
    #[error(transparent)]
    Db(#[from] jf_db::DbError),
    #[error("{0}")]
    Other(String),
}

/// One Jellyfin server to import.
#[derive(Debug, Clone)]
pub struct Source {
    /// Its config folder as mounted here (holds `data/jellyfin.db` and
    /// `root/default`).
    pub config_dir: PathBuf,
    /// The same folder as that server saw it, to translate stored paths
    /// (`/config` in the official image).
    pub config_prefix: String,
    /// Label for logs and reports, e.g. `video` or `music`.
    pub label: String,
    /// Media folder prefixes as the old server saw them and as they are
    /// mounted here, for when the old container used other mount points.
    /// Item ids are derived from paths, so mapped items get new ids and
    /// are matched by path.
    pub path_map: Vec<(String, String)>,
}

impl Source {
    /// A media path from the old server, as seen here.
    #[must_use]
    pub fn map_media(&self, path: &str) -> String {
        for (from, to) in &self.path_map {
            let from = from.trim_end_matches('/');
            if let Some(rest) = path.strip_prefix(from)
                && (rest.is_empty() || rest.starts_with('/'))
            {
                return format!("{}{rest}", to.trim_end_matches('/'));
            }
        }
        path.to_owned()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Run a scan of each imported library (without probing) so metadata
    /// and history can be matched to items. Without it only history and
    /// accounts are imported.
    pub scan: bool,
    /// Where copied images go (images from the old server's own metadata
    /// folder, which won't stay mounted).
    pub image_dir: PathBuf,
    /// The time zone the old servers ran in. Playback Reporting stores
    /// local times; UTC when not given (the official image's default).
    pub timezone: Option<chrono_tz::Tz>,
    /// Where trickplay tiles go (`<data_dir>/trickplay`); `None` leaves the
    /// old server's tiles behind.
    pub trickplay_dir: Option<PathBuf>,
    /// Signed-in devices not used for this many days aren't carried over
    /// (test and dev clients pile up). `None` keeps them all.
    pub session_max_age_days: Option<u32>,
}

/// What an import did, per source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub users: usize,
    pub users_merged: usize,
    /// Profile pictures copied over.
    pub user_images: usize,
    pub sessions: usize,
    pub api_keys: usize,
    /// Dashboard activity log entries carried over.
    pub activity_log: usize,
    pub libraries: usize,
    pub items_matched: usize,
    pub items_unmatched: usize,
    pub images: usize,
    pub user_data: usize,
    pub user_data_unattached: usize,
    /// Rows Jellyfin had detached from their item, matched again by key.
    pub user_data_recovered: usize,
    /// Detached rows whose key matched nothing.
    pub user_data_dropped: usize,
    pub display_preferences: usize,
    pub segments: usize,
    /// Versions merged by hand, carried over.
    pub merged_versions: usize,
    pub play_events: usize,
    pub collections: usize,
    pub collection_items: usize,
    pub playlists: usize,
    pub playlist_items: usize,
    /// Playlists with the same name (and so the same id) as one already
    /// imported; their entries were added to it.
    pub playlists_merged: usize,
    /// Raw UserData rows read (several per item before 10.11's migration
    /// collapsed keys) and how many of the merged rows are played or
    /// favourites.
    pub user_data_rows: usize,
    pub user_data_played: usize,
    pub user_data_favorites: usize,
    /// Entries in the old playlists and collections, entries a merged
    /// playlist already had, and entries naming neither an item id nor a
    /// path (dropped).
    pub playlist_entries_read: usize,
    pub playlist_entries_already: usize,
    pub collection_entries_read: usize,
    pub entries_unresolved: usize,
    /// Signed-in devices left behind as unused for too long.
    pub sessions_stale: usize,
    /// Items whose stream info and chapters came from the old server, and
    /// items whose file changed since it probed them (probed again).
    pub media_info: usize,
    pub media_info_stale: usize,
    /// Videos whose trickplay tiles were copied, and tile sets whose
    /// folder was missing or incomplete (made again by the generator).
    pub trickplay: usize,
    pub trickplay_missing: usize,
    /// Photos of people (and genre and studio images), kept by name.
    pub name_images: usize,
    /// Library tile pictures (and the Collections one).
    pub library_images: usize,
}

/// Import every source, in order. The first source's users keep their ids;
/// a later source's user with the same name is merged into the first.
///
/// # Errors
/// If the target already has users, an old database can't be read, or a
/// write fails.
pub async fn import(
    db: &Db,
    refresher: &Refresher,
    sources: &[Source],
    opts: &Options,
) -> Result<Vec<(String, Report)>, ImportError> {
    if db.user_count().await? > 0 {
        return Err(ImportError::NotEmpty);
    }
    // Open every source before writing anything, so a wrong path or an
    // unreadable database fails while the target is still empty.
    let opened = open_sources(sources).await?;
    if let Some(first) = sources.first() {
        adopt_identity(db, &first.config_dir).await?;
    }
    import_webhooks(db, sources).await?;
    let mut out = Vec::new();
    let mut libs_done = HashSet::new();
    for (src, old) in sources.iter().zip(opened) {
        let report = import_one(db, refresher, &old, src, opts, &mut libs_done).await?;
        tracing::info!(source = %src.label, ?report, "imported");
        out.push((src.label.clone(), report));
        old.close().await;
    }
    Ok(out)
}

/// Create and scan the sources' libraries only, ahead of the changeover.
/// An import into a copy of this database then only scans what changed
/// since, which turns a long first music scan into a quick walk. Run again,
/// it brings the libraries up to date.
///
/// # Errors
/// If an old database can't be read or a write fails.
pub async fn prescan(
    db: &Db,
    refresher: &Refresher,
    sources: &[Source],
) -> Result<Vec<(String, usize)>, ImportError> {
    let opened = open_sources(sources).await?;
    let opts = Options {
        scan: true,
        ..Options::default()
    };
    let mut out = Vec::new();
    let mut libs_done = HashSet::new();
    for (src, old) in sources.iter().zip(opened) {
        let n = import_libraries(db, refresher, &old, src, &opts, &mut libs_done).await?;
        out.push((src.label.clone(), n));
        old.close().await;
    }
    Ok(out)
}

const POLICY_FOLDER_LISTS: &[&str] = &[
    "EnabledFolders",
    "EnableContentDeletionFromFolders",
    "BlockedMediaFolders",
];
const CONFIG_FOLDER_LISTS: &[&str] = &["OrderedViews", "MyMediaExcludes", "LatestItemsExcludes"];

/// Replace the ids in `from` with the collections folder's id in the
/// listed folder-id arrays of a policy or configuration.
fn swap_folder_ids(v: &mut Value, keys: &[&str], from: &HashSet<JfId>) {
    if from.is_empty() {
        return;
    }
    let to = jf_db::collections_folder_id().to_n();
    for k in keys {
        let Some(list) = v.get_mut(*k).and_then(Value::as_array_mut) else {
            continue;
        };
        for e in list.iter_mut() {
            if e.as_str()
                .and_then(|s| s.parse::<JfId>().ok())
                .is_some_and(|i| from.contains(&i))
            {
                *e = Value::String(to.clone());
            }
        }
        let mut seen = HashSet::new();
        list.retain(|e| seen.insert(e.to_string()));
    }
}

/// The config document the server reads webhook destinations from
/// (`/System/Configuration/webhook`).
const WEBHOOK_CONFIG: &str = "webhook";

/// Carry over the Webhook plugin's destinations (Discord and the rest)
/// from every source, unless webhooks are already set up here.
async fn import_webhooks(db: &Db, sources: &[Source]) -> Result<(), ImportError> {
    if db.config_document(WEBHOOK_CONFIG).await?.is_some() {
        return Ok(());
    }
    let mut merged: Option<jf_webhook::WebhookConfig> = None;
    for src in sources {
        let file = src
            .config_dir
            .join("plugins/configurations/Jellyfin.Plugin.Webhook.xml");
        let Ok(xml) = std::fs::read_to_string(&file) else {
            continue;
        };
        match jf_webhook::WebhookConfig::from_plugin_xml(xml.trim_start_matches('\u{feff}')) {
            Ok(c) => match &mut merged {
                Some(m) => m.merge(c),
                None => merged = Some(c),
            },
            Err(e) => {
                tracing::warn!(source = %src.label, error = %e, "webhook settings unreadable; skipped");
            }
        }
    }
    if let Some(c) = merged {
        let value = serde_json::to_value(&c).map_err(|e| ImportError::Other(e.to_string()))?;
        db.save_config_document(WEBHOOK_CONFIG, &value).await?;
        tracing::info!(empty = c.is_empty(), "webhook destinations imported");
    }
    Ok(())
}

async fn open_sources(sources: &[Source]) -> Result<Vec<OldServer>, ImportError> {
    let mut opened = Vec::new();
    for src in sources {
        let mut old = OldServer::open(&src.config_dir).await?;
        let system = std::fs::read_to_string(src.config_dir.join("config").join("system.xml"))
            .unwrap_or_default();
        old.set_config_prefix(&src.config_prefix, xml_value(&system, "MetadataPath"));
        opened.push(old);
    }
    Ok(opened)
}

/// Create the source's libraries with their original ids (so views, user
/// access lists and display preferences keep pointing at them) and scan
/// them. A library already in the target from a prescan is scanned again,
/// which only picks up changes; one created by an earlier source in this
/// run (the same id on both servers) is left as it is. Returns how many
/// libraries were created.
async fn import_libraries(
    db: &Db,
    refresher: &Refresher,
    old: &OldServer,
    src: &Source,
    opts: &Options,
    done: &mut HashSet<JfId>,
) -> Result<usize, ImportError> {
    let mut created = 0;
    let mut libs = old.libraries(&src.config_dir, &src.config_prefix).await?;
    for lib in &mut libs {
        for p in &mut lib.paths {
            *p = src.map_media(p);
        }
    }
    for lib in &libs {
        // Collections are imported on their own; the boxsets "library" is
        // just their folder.
        if lib.collection_type.as_deref() == Some("boxsets") || !done.insert(lib.id) {
            continue;
        }
        let existing = db.libraries().await?;
        let name = if let Some(l) = existing.iter().find(|l| l.id == lib.id) {
            // From a prescan: follow folder or --map-path changes since.
            if l.paths != lib.paths {
                db.update_library_paths(lib.id, &lib.paths).await?;
            }
            // A prescan made it without the old server's settings.
            if l.options.as_object().is_none_or(serde_json::Map::is_empty)
                && lib.options.as_object().is_some_and(|o| !o.is_empty())
            {
                db.update_library_options(lib.id, &lib.options).await?;
            }
            l.name.clone()
        } else {
            let name = if existing
                .iter()
                .any(|l| l.name.eq_ignore_ascii_case(&lib.name))
            {
                format!("{} ({})", lib.name, src.label)
            } else {
                lib.name.clone()
            };
            db.create_library_with_id(
                lib.id,
                &name,
                lib.collection_type.as_deref(),
                &lib.paths,
                &lib.options,
            )
            .await?;
            created += 1;
            name
        };
        if opts.scan {
            match refresher.scan_library(lib.id).await {
                Ok(rep) => tracing::info!(
                    library = %name,
                    added = rep.scan.added,
                    updated = rep.scan.updated,
                    removed = rep.scan.removed,
                    "scanned"
                ),
                Err(e) => tracing::warn!(library = %name, error = %e, "scan skipped"),
            }
        }
    }
    Ok(created)
}

async fn import_one(
    db: &Db,
    refresher: &Refresher,
    old: &OldServer,
    src: &Source,
    opts: &Options,
    libs_done: &mut HashSet<JfId>,
) -> Result<Report, ImportError> {
    let mut r = Report::default();

    // Users. A name already present (from an earlier source) is the same
    // person: their history from this server joins that account.
    let mut user_map: HashMap<JfId, JfId> = HashMap::new();
    // The old boxsets library is skipped; folder lists naming it name our
    // collections folder instead, so restricted users keep Collections.
    let boxsets_libs: HashSet<JfId> = old
        .libraries(&src.config_dir, &src.config_prefix)
        .await?
        .into_iter()
        .filter(|l| l.collection_type.as_deref() == Some("boxsets"))
        .map(|l| l.id)
        .collect();
    for mut u in old.users().await? {
        swap_folder_ids(&mut u.policy, POLICY_FOLDER_LISTS, &boxsets_libs);
        swap_folder_ids(&mut u.configuration, CONFIG_FOLDER_LISTS, &boxsets_libs);
        if let Some(existing) = db.user_by_name(&u.name).await? {
            user_map.insert(u.id, existing.id);
            r.users_merged += 1;
            continue;
        }
        if db.import_user(&u).await? {
            user_map.insert(u.id, u.id);
            r.users += 1;
        }
    }

    // Profile pictures live in the old config folder; copy them out. A
    // merged account keeps the picture it already has.
    for (old_id, path) in old.user_images().await? {
        let Some(&uid) = user_map.get(&old_id) else {
            continue;
        };
        if db
            .user_by_id(uid)
            .await?
            .is_none_or(|u| u.image_path.is_some())
        {
            continue;
        }
        let Some(stored) =
            translate(&path, src).and_then(|p| copy_image(&p, src, uid, &opts.image_dir))
        else {
            continue;
        };
        db.set_user_image(uid, Some(&stored)).await?;
        r.user_images += 1;
    }

    let cutoff = opts
        .session_max_age_days
        .map(|d| Utc::now() - chrono::Duration::days(i64::from(d)));
    for s in old.sessions().await? {
        let Some(&user) = user_map.get(&s.user_id) else {
            continue;
        };
        if cutoff.is_some_and(|c| s.last_used_at < c) {
            r.sessions_stale += 1;
            continue;
        }
        if db
            .import_session(&ImportedSession { user_id: user, ..s })
            .await?
        {
            r.sessions += 1;
        }
    }
    for (token, name, created) in old.api_keys().await? {
        if db.import_api_key(&token, &name, created).await? {
            r.api_keys += 1;
        }
    }

    for mut a in old.activity_log().await? {
        // Entries about a user who was merged into another point at them.
        a.user_id = a.user_id.map(|u| user_map.get(&u).copied().unwrap_or(u));
        if db.import_activity(&a).await? {
            r.activity_log += 1;
        }
    }

    r.libraries = import_libraries(db, refresher, old, src, opts, libs_done).await?;

    // Collections keep their old ids. Created before metadata is matched,
    // so their overview and artwork come across like any item's.
    let boxsets = old
        .linked_lists(BOXSET_TYPE, &src.config_dir, &src.config_prefix)
        .await?;
    for b in &boxsets {
        // Same name on both servers, same id: the second adds its members.
        if db.item(b.id).await?.is_none() {
            db.create_collection(Some(b.id), &b.name).await?;
            r.collections += 1;
        }
    }

    // Playlists keep their old ids too (Jellify and the web client have
    // them saved), with their owner and shares moved to the merged users.
    let playlists = old
        .linked_lists(PLAYLIST_TYPE, &src.config_dir, &src.config_prefix)
        .await?;
    for p in &playlists {
        // Playlist ids hash "%AppDataPath%/playlists/<name>", so a playlist
        // with the same name on both servers has the same id: merge it,
        // keeping everyone's access (this owner gets an editing share).
        if let Some(info) = db.playlist_info(p.id).await? {
            let mut shares = info.shares.clone();
            let owner = p.owner.and_then(|o| user_map.get(&o).copied());
            let extra = p
                .shares
                .iter()
                .filter_map(|(u, edit)| Some((*user_map.get(u)?, *edit)))
                .chain(owner.map(|o| (o, true)));
            for (u, edit) in extra {
                if info.owner_user_id == Some(u) {
                    continue;
                }
                match shares.iter_mut().find(|(s, _)| *s == u) {
                    Some((_, e)) => *e |= edit,
                    None => shares.push((u, edit)),
                }
            }
            db.update_playlist(
                p.id,
                None,
                Some(info.is_public || p.is_public),
                Some(&shares),
            )
            .await?;
            r.playlists_merged += 1;
            continue;
        }
        db.create_playlist_with_id(&jf_db::NewPlaylist {
            id: p.id,
            name: p.name.clone(),
            owner_user_id: p.owner.and_then(|o| user_map.get(&o).copied()),
            media_type: p.media_type.clone(),
            is_public: p.is_public,
            shares: p
                .shares
                .iter()
                .filter_map(|(u, edit)| Some((*user_map.get(u)?, *edit)))
                .collect(),
            created_at: p
                .created
                .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)),
        })
        .await?;
        r.playlists += 1;
    }

    // Item metadata and images, for items the scan found.
    let ours = db.all_item_ids().await?;
    let by_path = db.item_ids_by_path().await?;
    let mut old_items = old.items().await?;
    for it in &mut old_items {
        if let Some(p) = &it.path {
            it.path = Some(src.map_media(p));
        }
    }
    let mut id_map: HashMap<JfId, JfId> = HashMap::new();
    for it in &old_items {
        let new = if ours.contains(&it.id) {
            Some(it.id)
        } else {
            it.path.as_ref().and_then(|p| by_path.get(p).copied())
        };
        if let Some(n) = new {
            id_map.insert(it.id, n);
        }
    }
    let providers = old.providers().await?;
    let people = old.people().await?;
    let locks = old.locked_fields().await?;
    let images = old.images().await?;
    r.library_images += import_library_images(db, old, src, opts, &images).await?;
    for it in &old_items {
        let Some(&id) = id_map.get(&it.id) else {
            if it.kind.is_some_and(|k| k.media_type().is_some()) {
                r.items_unmatched += 1;
            }
            // People, genres and studios have no item here; their photos
            // are kept by their by-name id.
            if let (
                Some(kind @ (ItemKind::Person | ItemKind::Genre | ItemKind::Studio)),
                Some(name),
                Some(imgs),
            ) = (it.kind, it.update.name.as_deref(), images.get(&it.id))
            {
                let nid = jf_db::name_id(kind, name);
                let records = image_records(imgs, src, nid, &opts.image_dir);
                if !records.is_empty() {
                    r.name_images += records.len();
                    db.put_name_images(nid, "imported", &records).await?;
                }
            }
            continue;
        };
        r.items_matched += 1;
        let mut u = it.update.clone();
        u.provider_ids = providers.get(&it.id).cloned().unwrap_or_default();
        if let Some(p) = people.get(&it.id) {
            u.metadata.insert("People".into(), Value::Array(p.clone()));
        }
        db.apply_local_metadata(id, &u, None).await?;
        // Jellyfin's metadata stands: no automatic internet lookups.
        db.mark_remote_imported(&[id]).await?;
        if let Some(t) = it.date_created {
            db.set_item_created(id, t).await?;
        }
        let mut lock: Vec<String> = locks.get(&it.id).cloned().unwrap_or_default();
        if it.is_locked {
            lock = vec!["All".into()];
        }
        if !lock.is_empty() {
            db.set_locked_fields(id, &lock).await?;
        }
        if let Some(imgs) = images.get(&it.id) {
            let local: HashSet<String> = db
                .item_images(id)
                .await?
                .into_iter()
                .map(|i| i.path)
                .collect();
            let fresh: Vec<OldImage> = imgs
                .iter()
                .filter(|i| translate(&i.path, src).is_none_or(|p| !local.contains(&p)))
                .cloned()
                .collect();
            let records = image_records(&fresh, src, id, &opts.image_dir);
            r.images += records.len();
            if !records.is_empty() {
                db.replace_images(id, "imported", &records).await?;
            }
        }
    }

    // Stream info and chapters from the old server's probes, for files
    // unchanged since (same size), so they needn't be probed again.
    let facts = db.media_file_facts().await?;
    let mut batch = Vec::new();
    for (old_id, m) in old.media_info().await? {
        let Some(id) = id_map.get(&old_id) else {
            continue;
        };
        let Some((size, modified)) = facts.get(id) else {
            continue;
        };
        // Stale, or numbered in a way that would point at wrong streams:
        // the file is probed again instead.
        if m.size.is_none() || *size != m.size || !m.info.stream_indexes_ok() {
            r.media_info_stale += 1;
            continue;
        }
        batch.push((*id, m.info, modified.clone()));
        if batch.len() >= 1000 {
            r.media_info += batch.len();
            db.set_media_info_batch(&batch).await?;
            batch.clear();
        }
    }
    r.media_info += batch.len();
    db.set_media_info_batch(&batch).await?;

    // Collection members, in order: by old id, then by path. Members not
    // found keep their old id and attach when they appear.
    // An entry not found among the scanned items gets the id the scanner
    // will give it at its (mapped) path, using the old item's type, or
    // Audio for an audio playlist; failing that it keeps its old id.
    let old_by_id: HashMap<JfId, &OldItem> = old_items.iter().map(|i| (i.id, i)).collect();
    let old_by_path: HashMap<&str, &OldItem> = old_items
        .iter()
        .filter_map(|i| Some((i.path.as_deref()?, i)))
        .collect();
    let resolve = |item: Option<JfId>, path: Option<&str>, audio: bool| -> Option<JfId> {
        if let Some(i) = item {
            if let Some(&n) = id_map.get(&i) {
                return Some(n);
            }
            if ours.contains(&i) {
                return Some(i);
            }
        }
        let mapped = path.map(|p| src.map_media(p));
        if let Some(p) = &mapped
            && let Some(&n) = by_path.get(p)
        {
            return Some(n);
        }
        let old = item
            .and_then(|i| old_by_id.get(&i))
            .or_else(|| old_by_path.get(mapped.as_deref()?))
            .copied();
        let path = mapped.or_else(|| old?.path.clone());
        let kind = old
            .and_then(|o| o.kind)
            .or(audio.then_some(ItemKind::Audio));
        match (kind, path) {
            (Some(k), Some(p)) => Some(JfId::for_item(k.type_full_name(), &p, false)),
            _ => item.or_else(|| old.map(|o| o.id)),
        }
    };
    for b in &boxsets {
        r.collection_entries_read += b.entries.len();
        let mut members = Vec::new();
        for (i, p) in &b.entries {
            match resolve(*i, p.as_deref(), false) {
                Some(m) => members.push(m),
                None => {
                    r.entries_unresolved += 1;
                    tracing::warn!(collection = %b.name, ?p, "collection entry names no item; skipped");
                }
            }
        }
        r.collection_items += members.len();
        db.add_to_collection(b.id, &members).await?;
    }

    // Playlist entries. Upstream uses the item id as the entry id; a track
    // that appears twice gets a fresh id for the repeat.
    for p in &playlists {
        // A merged playlist: entries the first server's copy already has
        // aren't added again (a track there twice covers two repeats here).
        let existing = db.playlist_entries(p.id).await?;
        let mut present: HashMap<JfId, usize> = HashMap::new();
        for (_, i) in &existing {
            *present.entry(*i).or_default() += 1;
        }
        let mut seen: HashSet<JfId> = existing.iter().map(|(e, _)| *e).collect();
        let audio = p.media_type.as_deref() == Some("Audio");
        let mut entries = Vec::new();
        r.playlist_entries_read += p.entries.len();
        for (i, path) in &p.entries {
            let Some(item) = resolve(*i, path.as_deref(), audio) else {
                r.entries_unresolved += 1;
                tracing::warn!(playlist = %p.name, ?path, "playlist entry names no item; skipped");
                continue;
            };
            if let Some(n) = present.get_mut(&item).filter(|n| **n > 0) {
                *n -= 1;
                r.playlist_entries_already += 1;
                continue;
            }
            let entry_id = if seen.insert(item) {
                item
            } else {
                JfId::new_random()
            };
            entries.push(jf_db::NewPlaylistEntry {
                entry_id,
                item_id: item,
                item_path: path.as_deref().map(|p| src.map_media(p)),
            });
        }
        r.playlist_items += entries.len();
        db.add_playlist_entries(p.id, &entries).await?;
    }

    // Watch history and favourites. Several rows per item and user (one per
    // custom data key) collapse into one.
    let paths: HashMap<JfId, &str> = old_items
        .iter()
        .filter_map(|i| Some((i.id, i.path.as_deref()?)))
        .collect();
    let mut merged: HashMap<(JfId, JfId), UserData> = HashMap::new();
    let keys = data_keys(&old_items, &providers);
    for (old_item, old_user, key, d) in old.user_data().await? {
        r.user_data_rows += 1;
        let Some(&user) = user_map.get(&old_user) else {
            continue;
        };
        // Jellyfin 10.11 parked rows it couldn't match to an item on a
        // placeholder; their user-data key still names the item.
        let old_item = if old_item == DETACHED {
            match key.as_deref().and_then(|k| resolve_key(k, &keys)) {
                Some(i) => {
                    r.user_data_recovered += 1;
                    i
                }
                None => {
                    r.user_data_dropped += 1;
                    continue;
                }
            }
        } else {
            old_item
        };
        let item = id_map.get(&old_item).copied().unwrap_or_else(|| {
            paths
                .get(&old_item)
                .and_then(|p| by_path.get(*p).copied())
                .unwrap_or(old_item)
        });
        let e = merged.entry((user, item)).or_default();
        let newer = d.last_played_at > e.last_played_at;
        e.played |= d.played;
        e.play_count = e.play_count.max(d.play_count);
        e.is_favorite |= d.is_favorite;
        if newer || e.playback_position_ticks == 0 {
            e.playback_position_ticks = d.playback_position_ticks;
        }
        e.last_played_at = e.last_played_at.max(d.last_played_at);
        e.rating = d.rating.or(e.rating);
        e.audio_stream_index = d.audio_stream_index.or(e.audio_stream_index);
        e.subtitle_stream_index = d.subtitle_stream_index.or(e.subtitle_stream_index);
    }
    let now_ours = db.all_item_ids().await?;
    for ((user, item), d) in &merged {
        // History from a second server merges with the first's.
        let mut d = d.clone();
        if let Some(prev) = db.user_data(*user, &[*item]).await?.remove(item) {
            d.played |= prev.played;
            d.play_count = d.play_count.max(prev.play_count);
            d.is_favorite |= prev.is_favorite;
            // Playback state comes from whichever server saw it last; the
            // other fills in what that one doesn't have.
            let (new, old) = if prev.last_played_at > d.last_played_at {
                (prev.clone(), d.clone())
            } else {
                (d.clone(), prev.clone())
            };
            d.playback_position_ticks = if new.playback_position_ticks != 0 {
                new.playback_position_ticks
            } else {
                old.playback_position_ticks
            };
            d.rating = new.rating.or(old.rating);
            d.audio_stream_index = new.audio_stream_index.or(old.audio_stream_index);
            d.subtitle_stream_index = new.subtitle_stream_index.or(old.subtitle_stream_index);
            d.last_played_at = d.last_played_at.max(prev.last_played_at);
        }
        db.put_user_data(*user, *item, &d).await?;
        r.user_data += 1;
        r.user_data_played += usize::from(d.played);
        r.user_data_favorites += usize::from(d.is_favorite);
        if !now_ours.contains(item) {
            r.user_data_unattached += 1;
        }
    }

    for (user, id, client, prefs) in old.display_preferences().await? {
        let Some(&user) = user_map.get(&user) else {
            continue;
        };
        db.set_display_preferences(user, &id, &client, &prefs)
            .await?;
        r.display_preferences += 1;
    }

    for s in old.segments().await? {
        let item = id_map.get(&s.item).copied().unwrap_or(s.item);
        db.upsert_media_segment(s.id, item, &s.kind, s.start, s.end, s.provider.as_deref())
            .await?;
        r.segments += 1;
    }

    // Versions merged by hand on the old server.
    let mut merges: HashMap<JfId, Vec<JfId>> = HashMap::new();
    for (alt, primary) in old.merged_versions().await? {
        if let (Some(&alt), Some(&primary)) = (id_map.get(&alt), id_map.get(&primary)) {
            merges.entry(primary).or_default().push(alt);
        }
    }
    for (primary, alts) in &merges {
        db.merge_versions(*primary, alts).await?;
        r.merged_versions += alts.len();
    }

    // Trickplay tiles, so seek previews needn't be made again.
    if let Some(dest) = &opts.trickplay_dir {
        let media: HashMap<JfId, &str> = old_items
            .iter()
            .filter_map(|i| Some((i.id, i.path.as_deref()?)))
            .collect();
        let old_root = src.config_dir.join("data").join("trickplay");
        let mut sets: HashMap<JfId, Vec<jf_db::TrickplayInfo>> = HashMap::new();
        for t in old.trickplay().await? {
            let Some(&item) = id_map.get(&t.item) else {
                continue;
            };
            let i = t.info;
            let name = jf_trickplay::set_name(i.width, i.tile_width, i.tile_height);
            let candidates = [
                Some(jf_trickplay::item_dir(&old_root, t.item).join(&name)),
                media
                    .get(&t.item)
                    .map(|p| Path::new(p).with_extension("trickplay").join(&name)),
            ];
            let to = jf_trickplay::set_dir(dest, item, i.width, i.tile_width, i.tile_height);
            let mut copied = false;
            for from in candidates.into_iter().flatten() {
                if copy_tiles(&from, &to, jf_trickplay::tile_count(&i)).await {
                    copied = true;
                    break;
                }
            }
            if copied {
                sets.entry(item).or_default().push(i);
            } else {
                r.trickplay_missing += 1;
            }
        }
        for (item, list) in &sets {
            db.save_trickplay(*item, list).await?;
        }
        r.trickplay += sets.len();
    }

    // Playback Reporting's log, if the plugin was installed.
    for p in old
        .playback_reporting(&src.config_dir, opts.timezone.unwrap_or(chrono_tz::UTC))
        .await?
    {
        let Some(&user) = user_map.get(&p.user) else {
            continue;
        };
        let item = id_map.get(&p.item).copied().unwrap_or(p.item);
        let detail = json!({
            "Source": "PlaybackReporting",
            "ItemName": p.item_name,
            "ItemType": p.item_type,
            "PlaybackMethod": p.method,
            "DeviceName": p.device,
        });
        db.import_play_event(
            user,
            item,
            "stop",
            None,
            p.client.as_deref(),
            Some(p.seconds * 10_000_000),
            None,
            Some(&detail),
            p.at,
        )
        .await?;
        r.play_events += 1;
    }
    Ok(r)
}

/// Copy a tile folder holding tiles `0..tiles`; false if it hasn't them
/// all (nothing is left behind then).
async fn copy_tiles(from: &Path, to: &Path, tiles: i64) -> bool {
    if tiles <= 0 || !(0..tiles).all(|n| from.join(format!("{n}.jpg")).is_file()) {
        return false;
    }
    let copy = async {
        tokio::fs::create_dir_all(to).await?;
        for n in 0..tiles {
            let f = format!("{n}.jpg");
            // A re-import over a kept trickplay dir: item ids are stable, so
            // a tile of the same size is already the right one. Skipping it
            // saves re-reading tens of GB from the media disks.
            if same_size(&from.join(&f), &to.join(&f)).await {
                continue;
            }
            tokio::fs::copy(from.join(&f), to.join(&f)).await?;
        }
        Ok::<_, std::io::Error>(())
    };
    match copy.await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(from = %from.display(), error = %e, "copying trickplay tiles");
            let _ = tokio::fs::remove_dir_all(to).await;
            false
        }
    }
}

async fn same_size(a: &Path, b: &Path) -> bool {
    match (tokio::fs::metadata(a).await, tokio::fs::metadata(b).await) {
        (Ok(a), Ok(b)) => b.is_file() && a.len() == b.len(),
        _ => false,
    }
}

/// Take over the first server's id and name, so its clients see the same
/// server (some check the id they stored at login).
async fn adopt_identity(db: &Db, config_dir: &Path) -> Result<(), ImportError> {
    let id = std::fs::read_to_string(config_dir.join("data").join("device.txt"))
        .ok()
        // Jellyfin writes it with a UTF-8 byte-order mark.
        .and_then(|s| s.trim_start_matches('\u{feff}').trim().parse::<JfId>().ok());
    let system =
        std::fs::read_to_string(config_dir.join("config").join("system.xml")).unwrap_or_default();
    let mut settings = db.server_settings("Jellyfin").await?;
    // The old server was set up: clients must not land in the setup wizard.
    settings.startup_wizard_completed = true;
    for (tag, field) in [
        (
            "PreferredMetadataLanguage",
            &mut settings.preferred_metadata_language,
        ),
        ("MetadataCountryCode", &mut settings.metadata_country_code),
        ("UICulture", &mut settings.ui_culture),
    ] {
        if let Some(v) = xml_value(&system, tag) {
            *field = v;
        }
    }
    let name = xml_value(&system, "ServerName");
    if let Some(id) = id {
        tracing::info!(server_id = %id, "keeping the old server id");
        settings.server_id = id;
    } else {
        tracing::warn!(
            "old server id not found (data/device.txt); clients may ask to sign in again"
        );
    }
    if let Some(n) = name {
        settings.server_name = n;
    }
    db.save_server_settings(&settings).await?;
    Ok(())
}

/// The text of the first `<tag>` element, unescaped. Enough for
/// Jellyfin's flat `system.xml`.
fn xml_value(xml: &str, tag: &str) -> Option<String> {
    let start = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = start + xml[start..].find(&format!("</{tag}>"))?;
    let v = xml[start..end]
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    let v = v.trim().to_owned();
    (!v.is_empty()).then_some(v)
}

const PLAYLIST_TYPE: &str = "MediaBrowser.Controller.Playlists.Playlist";
const BOXSET_TYPE: &str = "MediaBrowser.Controller.Entities.Movies.BoxSet";

/// The placeholder item Jellyfin 10.11 moves unmatched user data to.
const DETACHED: JfId = JfId(uuid::Uuid::from_u128(1));

/// User-data keys Jellyfin derives from items (`BaseItem.GetUserDataKeys`):
/// the item id, and for videos the IMDb or TMDB id. Keys shared by several
/// items are ambiguous and left out.
fn data_keys(
    items: &[OldItem],
    providers: &HashMap<JfId, Vec<(String, String)>>,
) -> HashMap<String, JfId> {
    let mut seen: HashMap<String, Option<JfId>> = HashMap::new();
    let mut add = |k: String, id: JfId| {
        seen.entry(k)
            .and_modify(|e| {
                if *e != Some(id) {
                    *e = None;
                }
            })
            .or_insert(Some(id));
    };
    let ids = |id: JfId, names: &[&str]| -> Vec<String> {
        providers
            .get(&id)
            .map(|l| {
                l.iter()
                    .filter(|(p, _)| names.iter().any(|n| p.eq_ignore_ascii_case(n)))
                    .map(|(_, v)| v.clone())
                    .collect()
            })
            .unwrap_or_default()
    };
    for it in items {
        match it.kind {
            // Video.GetUserDataKeys: IMDb, TMDB.
            Some(ItemKind::Movie | ItemKind::Video) => {
                for v in ids(it.id, &["Imdb", "Tmdb"]) {
                    add(v, it.id);
                }
            }
            // Series.GetUserDataKeys: custom, TVDB, IMDb.
            Some(ItemKind::Series) => {
                for v in ids(it.id, &["Custom", "Tvdb", "Imdb"]) {
                    add(v, it.id);
                }
            }
            // Episode.GetUserDataKeys: each series key plus season and
            // episode number as "SSSEEE".
            Some(ItemKind::Episode) => {
                let (Some(series), Some(s), Some(e)) = (
                    it.series_id,
                    it.update.parent_index_number,
                    it.update.index_number,
                ) else {
                    continue;
                };
                for v in ids(series, &["Custom", "Tvdb", "Imdb"]) {
                    add(format!("{v}{s:03}{e:03}"), it.id);
                }
            }
            _ => {}
        }
    }
    seen.into_iter()
        .filter_map(|(k, v)| Some((k, v?)))
        .collect()
}

fn resolve_key(key: &str, keys: &HashMap<String, JfId>) -> Option<JfId> {
    if let Ok(id) = key.parse::<JfId>()
        && id != DETACHED
    {
        return Some(id);
    }
    keys.get(key).copied()
}

/// A path the old server stored, as seen from here.
fn translate(path: &str, src: &Source) -> Option<String> {
    let prefix = src.config_prefix.trim_end_matches('/');
    if !prefix.is_empty()
        && let Some(rest) = path.strip_prefix(prefix)
        && (rest.is_empty() || rest.starts_with('/'))
    {
        return Some(format!(
            "{}{rest}",
            src.config_dir.to_string_lossy().trim_end_matches('/')
        ));
    }
    // Media paths stay as they are unless remapped.
    path.starts_with('/').then(|| src.map_media(path))
}

/// The old server's pictures for its library tiles, uploaded or made by
/// it, so My Media looks as it did. A picture a person uploaded here wins.
/// The old boxsets library's picture goes to Collections.
async fn import_library_images(
    db: &Db,
    old: &OldServer,
    src: &Source,
    opts: &Options,
    images: &HashMap<JfId, Vec<OldImage>>,
) -> Result<usize, ImportError> {
    let mut n = 0;
    for lib in old.libraries(&src.config_dir, &src.config_prefix).await? {
        let Some(imgs) = images.get(&lib.id) else {
            continue;
        };
        let id = if lib.collection_type.as_deref() == Some("boxsets") {
            jf_db::collections_folder_id()
        } else {
            lib.id
        };
        if db.item(id).await?.is_none() {
            continue;
        }
        let mine = db.item_images(id).await?;
        if mine.iter().any(|i| i.source == "user") {
            continue;
        }
        let records = image_records(imgs, src, id, &opts.image_dir);
        if records.is_empty() {
            continue;
        }
        n += records.len();
        db.replace_images(id, "imported", &records).await?;
        // A picture this server made before the import gives way.
        for made in mine.iter().filter(|i| i.source == "generated") {
            let _ = std::fs::remove_file(&made.path);
        }
        db.replace_images(id, "generated", &[]).await?;
    }
    Ok(n)
}

/// The old server's images of an item as records here, copied out of its
/// config folder.
fn image_records(imgs: &[OldImage], src: &Source, id: JfId, dir: &Path) -> Vec<ImageRecord> {
    imgs.iter()
        .filter_map(|img| {
            let path = translate(&img.path, src)?;
            let stored = copy_image(&path, src, id, dir)?;
            Some(ImageRecord {
                image_type: img.image_type.clone(),
                path: stored,
                width: img.width,
                height: img.height,
                blurhash: img.blurhash.clone(),
                modified_at: img
                    .modified
                    .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// Copy an image out of the old config folder, so the import doesn't
/// depend on it staying mounted. Images next to the media stay put.
fn copy_image(path: &str, src: &Source, item: JfId, dir: &Path) -> Option<String> {
    let p = Path::new(path);
    if !p.is_file() {
        return None;
    }
    if !p.starts_with(&src.config_dir) {
        return Some(path.to_owned());
    }
    let name = p.file_name()?.to_string_lossy().into_owned();
    let n = item.to_n();
    let dest = dir.join(&n[..2]).join(&n).join(name);
    std::fs::create_dir_all(dest.parent()?).ok()?;
    if !dest.exists() {
        std::fs::copy(p, &dest).ok()?;
    }
    Some(dest.to_string_lossy().into_owned())
}

/// Parse a date as EF Core stores it (`2024-05-01 18:22:33.1234567`, UTC).
pub(crate) fn parse_date(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if s.is_empty() || s.starts_with("0001-01-01") {
        return None;
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.with_timezone(&Utc));
    }
    for f in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(t) = chrono::NaiveDateTime::parse_from_str(s, f) {
            return Some(t.and_utc());
        }
    }
    None
}

/// Metadata columns of an old item.
#[derive(Debug, Clone)]
pub(crate) struct OldItem {
    pub id: JfId,
    pub kind: Option<ItemKind>,
    pub path: Option<String>,
    pub update: MetadataUpdate,
    pub is_locked: bool,
    pub date_created: Option<DateTime<Utc>>,
    pub series_id: Option<JfId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn copy_tiles_skips_tiles_already_there() {
        let tmp = tempfile::tempdir().unwrap();
        let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("0.jpg"), b"aaaa").unwrap();
        std::fs::write(from.join("1.jpg"), b"bbbb").unwrap();
        // 0.jpg kept from an earlier import (same size, marked so we can
        // tell it wasn't rewritten); 1.jpg is stale (different size).
        std::fs::write(to.join("0.jpg"), b"KEPT").unwrap();
        std::fs::write(to.join("1.jpg"), b"old").unwrap();
        assert!(copy_tiles(&from, &to, 2).await);
        assert_eq!(std::fs::read(to.join("0.jpg")).unwrap(), b"KEPT");
        assert_eq!(std::fs::read(to.join("1.jpg")).unwrap(), b"bbbb");
    }

    #[test]
    fn dates_and_paths() {
        assert_eq!(
            parse_date("2024-05-01 18:22:33.1234567")
                .unwrap()
                .to_rfc3339(),
            "2024-05-01T18:22:33.123456700+00:00"
        );
        assert_eq!(parse_date("0001-01-01 00:00:00"), None);
        let src = Source {
            config_dir: "/old/video".into(),
            config_prefix: "/config".into(),
            label: "video".into(),
            path_map: vec![("/media".into(), "/mnt/speedy".into())],
        };
        assert_eq!(
            translate("/media/plex/movies/A/poster.jpg", &src).as_deref(),
            Some("/mnt/speedy/plex/movies/A/poster.jpg")
        );
        assert_eq!(src.map_media("/mediax/a"), "/mediax/a");
        assert_eq!(
            translate("/config/metadata/library/ab/x/poster.jpg", &src).as_deref(),
            Some("/old/video/metadata/library/ab/x/poster.jpg")
        );
        assert_eq!(
            translate("/mnt/speedy/plex/movies/A/poster.jpg", &src).as_deref(),
            Some("/mnt/speedy/plex/movies/A/poster.jpg")
        );
        assert_eq!(
            translate("/configuration/x", &src).as_deref(),
            Some("/configuration/x")
        );
    }
}
