//! The local metadata pass: NFO files and images found next to the media.
//!
//! Each item gets a fingerprint of the files its metadata could come from
//! (the NFO file and the image files, with their modification times). Only
//! items whose fingerprint changed are read again, so a rescan of an
//! unchanged library touches the disk but not the database.

use std::path::Path;
use std::time::SystemTime;

use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{ImageRecord, MetadataUpdate, RefreshTarget};
use jf_library::images::{ImageTarget, local_images};
use jf_library::nfo::{LocalMetadata, find_nfo, read_nfo};
use md5::{Digest, Md5};

/// Bump to make every item re-read its local metadata once, after a change
/// to how NFO files or images are interpreted.
const FINGERPRINT_VERSION: &str = "1";

/// Ticks (100 ns) per minute.
const TICKS_PER_MINUTE: i64 = 600_000_000;

/// What the local pass found for one item whose files changed.
#[derive(Debug)]
pub(crate) struct LocalResult {
    pub id: JfId,
    pub fingerprint: String,
    pub metadata: Option<MetadataUpdate>,
    pub images: Vec<ImageRecord>,
}

/// Read local metadata for the targets whose fingerprint changed. Blocking:
/// run it off the async runtime.
pub(crate) fn local_pass(targets: &[RefreshTarget]) -> Vec<LocalResult> {
    targets.iter().filter_map(local_for).collect()
}

fn local_for(t: &RefreshTarget) -> Option<LocalResult> {
    let path_is_dir = t.path.as_deref().is_some_and(|p| Path::new(p).is_dir());
    let images = local_images(&ImageTarget {
        kind: t.kind,
        path: t.path.as_deref(),
        path_is_dir,
        in_mixed_folder: t.in_mixed_folder,
        season_number: t.index_number,
        season_name: Some(&t.name),
        series_path: t.series_path.as_deref(),
    });
    let nfo = t
        .path
        .as_deref()
        .and_then(|p| find_nfo(t.kind, Path::new(p), path_is_dir, t.in_mixed_folder));

    let mut h = Md5::new();
    h.update(FINGERPRINT_VERSION);
    let mut stamp = |label: &str, p: &Path| {
        h.update(label);
        h.update(p.to_string_lossy().as_bytes());
        h.update(modified(p).unwrap_or_default());
        h.update([0]);
    };
    if let Some(n) = &nfo {
        stamp("nfo", n);
    }
    for img in &images {
        stamp(img.image_type, Path::new(&img.path));
    }
    let fingerprint = format!("{:x}", h.finalize());
    if t.local_fingerprint.as_deref() == Some(fingerprint.as_str()) {
        return None;
    }

    let metadata = nfo
        .as_deref()
        .and_then(read_nfo)
        .map(|m| to_update(t.kind, m));
    let images = images
        .into_iter()
        .map(|i| ImageRecord {
            image_type: i.image_type.to_owned(),
            modified_at: modified(Path::new(&i.path)).unwrap_or_default(),
            path: i.path,
            width: None,
            height: None,
            blurhash: None,
        })
        .collect();
    Some(LocalResult {
        id: t.id,
        fingerprint,
        metadata,
        images,
    })
}

fn modified(p: &Path) -> Option<String> {
    let t: SystemTime = std::fs::metadata(p).and_then(|m| m.modified()).ok()?;
    let t: chrono::DateTime<chrono::Utc> = t.into();
    Some(t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true))
}

/// NFO fields as a database update, the way upstream maps them onto an item.
pub(crate) fn to_update(kind: ItemKind, m: LocalMetadata) -> MetadataUpdate {
    let mut meta = serde_json::Map::new();
    let mut list = |key: &str, v: Vec<String>| {
        if !v.is_empty() {
            meta.insert(key.to_owned(), v.into());
        }
    };
    list("Genres", m.genres);
    list("Studios", m.studios);
    list("Tags", m.tags);
    list("ProductionLocations", m.countries);
    if !m.people.is_empty() {
        meta.insert(
            "People".to_owned(),
            serde_json::to_value(&m.people).unwrap_or_default(),
        );
    }
    if let Some(s) = m.status {
        meta.insert("Status".to_owned(), s.into());
    }
    if let Some(c) = m.collection {
        meta.insert("CollectionName".to_owned(), c.into());
    }

    let (index, parent_index) = match kind {
        ItemKind::Episode => (m.episode_number, m.season_number),
        ItemKind::Season => (m.season_number, None),
        _ => (None, None),
    };
    MetadataUpdate {
        name: m.title.filter(|t| !t.trim().is_empty()),
        original_title: m.original_title,
        forced_sort_name: m.sort_title,
        overview: m.overview,
        tagline: m.tagline,
        official_rating: m.official_rating,
        community_rating: m.community_rating,
        critic_rating: m.critic_rating,
        production_year: m
            .year
            .or_else(|| m.premiere_date.map(|d| chrono::Datelike::year(&d))),
        premiere_date: m.premiere_date,
        end_date: m.end_date,
        index_number: index,
        parent_index_number: parent_index,
        index_number_end: if kind == ItemKind::Episode {
            m.episode_number_end
        } else {
            None
        },
        run_time_ticks: m
            .runtime_minutes
            .filter(|&r| r > 0)
            .map(|r| i64::from(r) * TICKS_PER_MINUTE),
        metadata: meta,
        provider_ids: m.provider_ids.into_iter().collect(),
        lock: m.locked,
    }
}
