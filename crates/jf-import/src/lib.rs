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
}

/// What an import did, per source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub users: usize,
    pub users_merged: usize,
    pub sessions: usize,
    pub api_keys: usize,
    pub libraries: usize,
    pub items_matched: usize,
    pub items_unmatched: usize,
    pub images: usize,
    pub user_data: usize,
    pub user_data_unattached: usize,
    pub display_preferences: usize,
    pub segments: usize,
    pub play_events: usize,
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
    let mut opened = Vec::new();
    for src in sources {
        opened.push(OldServer::open(&src.config_dir).await?);
    }
    let mut out = Vec::new();
    for (src, old) in sources.iter().zip(opened) {
        let report = import_one(db, refresher, &old, src, opts).await?;
        tracing::info!(source = %src.label, ?report, "imported");
        out.push((src.label.clone(), report));
        old.close().await;
    }
    Ok(out)
}

async fn import_one(
    db: &Db,
    refresher: &Refresher,
    old: &OldServer,
    src: &Source,
    opts: &Options,
) -> Result<Report, ImportError> {
    let mut r = Report::default();

    // Users. A name already present (from an earlier source) is the same
    // person: their history from this server joins that account.
    let mut user_map: HashMap<JfId, JfId> = HashMap::new();
    for u in old.users().await? {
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

    for s in old.sessions().await? {
        let Some(&user) = user_map.get(&s.user_id) else {
            continue;
        };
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

    // Libraries, with their original ids so views, user access lists and
    // display preferences keep pointing at them.
    let libs = old.libraries(&src.config_dir, &src.config_prefix).await?;
    let existing: HashSet<JfId> = db.libraries().await?.iter().map(|l| l.id).collect();
    for lib in &libs {
        if existing.contains(&lib.id) {
            continue;
        }
        let name = if db
            .libraries()
            .await?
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
            &json!({}),
        )
        .await?;
        r.libraries += 1;
        if opts.scan {
            match refresher.scan_library(lib.id).await {
                Ok(rep) => tracing::info!(library = %name, added = rep.scan.added, "scanned"),
                Err(e) => tracing::warn!(library = %name, error = %e, "scan skipped"),
            }
        }
    }

    // Item metadata and images, for items the scan found.
    let ours = db.all_item_ids().await?;
    let by_path = db.item_ids_by_path().await?;
    let old_items = old.items().await?;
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
    for it in &old_items {
        let Some(&id) = id_map.get(&it.id) else {
            if it.kind.is_some_and(|k| k.media_type().is_some()) {
                r.items_unmatched += 1;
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
            let mut records = Vec::new();
            for img in imgs {
                let Some(path) = translate(&img.path, src) else {
                    continue;
                };
                if local.contains(&path) {
                    continue;
                }
                let Some(stored) = copy_image(&path, src, id, &opts.image_dir) else {
                    continue;
                };
                records.push(ImageRecord {
                    image_type: img.image_type.clone(),
                    path: stored,
                    width: img.width,
                    height: img.height,
                    blurhash: img.blurhash.clone(),
                    modified_at: img
                        .modified
                        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
                        .unwrap_or_default(),
                });
            }
            r.images += records.len();
            if !records.is_empty() {
                db.replace_images(id, "imported", &records).await?;
            }
        }
    }

    // Watch history and favourites. Several rows per item and user (one per
    // custom data key) collapse into one.
    let paths: HashMap<JfId, &str> = old_items
        .iter()
        .filter_map(|i| Some((i.id, i.path.as_deref()?)))
        .collect();
    let mut merged: HashMap<(JfId, JfId), UserData> = HashMap::new();
    for (old_item, old_user, d) in old.user_data().await? {
        let Some(&user) = user_map.get(&old_user) else {
            continue;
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

    // Playback Reporting's log, if the plugin was installed.
    for p in old.playback_reporting(&src.config_dir).await? {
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
    // Media paths stay as they are (the media is mounted at the same path).
    path.starts_with('/').then(|| path.to_owned())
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
        };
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
