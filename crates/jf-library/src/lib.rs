//! Library scanning: turning folders on disk into the item tree Jellyfin
//! clients expect (movies; series, seasons and episodes; extras and
//! alternate versions; music artists, albums and tracks), with the item
//! ids Jellyfin itself would assign.

mod common;
pub mod fs;
pub mod images;
mod movies;
mod music;
pub mod nfo;
mod tv;

use jf_core::id::JfId;
use jf_core::item::{ItemKind, ScannedItem};

/// What a library holds, as Jellyfin's `CollectionType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionType {
    Movies,
    TvShows,
    Music,
    Mixed,
}

impl CollectionType {
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "movies" => Some(Self::Movies),
            "tvshows" => Some(Self::TvShows),
            "music" => Some(Self::Music),
            "mixed" | "" => Some(Self::Mixed),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movies => "movies",
            Self::TvShows => "tvshows",
            Self::Music => "music",
            Self::Mixed => "mixed",
        }
    }
}

/// A library to scan.
#[derive(Debug, Clone)]
pub struct Library {
    /// The library's CollectionFolder item id.
    pub id: JfId,
    pub collection_type: CollectionType,
    /// Folders on disk, `/`-separated.
    pub paths: Vec<String>,
}

/// The item id Jellyfin would give an item of `kind` at `path`.
#[must_use]
pub fn item_id(kind: ItemKind, path: &str) -> JfId {
    JfId::for_item(kind.type_full_name(), path, false)
}

/// Why a scan was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanError {
    /// A library folder is missing, unreadable or empty. Scanning it would
    /// remove every item (and its watch history) when, say, a disk is not
    /// mounted, so the scan is abandoned instead.
    FolderUnavailable(String),
    /// Some folders or files below the library folders could not be read.
    /// A partial scan would remove their items, so it is abandoned.
    ReadErrors(Vec<String>),
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FolderUnavailable(p) => {
                write!(f, "library folder {p} is missing, unreadable or empty")
            }
            Self::ReadErrors(errs) => {
                write!(f, "{} paths could not be read", errs.len())?;
                if let Some(first) = errs.first() {
                    write!(f, ", first: {first}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ScanError {}

/// Walk a library's folders and return every item found. Blocking; run it
/// on a blocking thread.
///
/// # Errors
/// [`ScanError::FolderUnavailable`] if any library folder can't be listed
/// or is empty; [`ScanError::ReadErrors`] if anything below them couldn't
/// be read.
pub fn scan(library: &Library) -> Result<Vec<ScannedItem>, ScanError> {
    for root in &library.paths {
        let readable = std::fs::read_dir(root).is_ok_and(|mut d| d.next().is_some());
        if !readable {
            return Err(ScanError::FolderUnavailable(root.clone()));
        }
    }
    fs::reset_errors();
    let mut out = Vec::new();
    for root in &library.paths {
        let root = root.trim_end_matches('/');
        match library.collection_type {
            CollectionType::Movies | CollectionType::Mixed => {
                movies::scan_root(library, root, &mut out);
            }
            CollectionType::TvShows => tv::scan_root(library, root, &mut out),
            CollectionType::Music => music::scan_root(library, root, &mut out),
        }
    }
    let errors = fs::take_errors();
    if !errors.is_empty() {
        return Err(ScanError::ReadErrors(errors));
    }
    prune_empty_folders(&mut out);
    Ok(out)
}

/// Drop plain folders that ended up with nothing in them.
fn prune_empty_folders(items: &mut Vec<ScannedItem>) {
    loop {
        let before = items.len();
        let parents: std::collections::HashSet<JfId> =
            items.iter().filter_map(|i| i.parent_id).collect();
        items.retain(|i| i.kind != ItemKind::Folder || parents.contains(&i.id));
        if items.len() == before {
            break;
        }
    }
}

/// Jellyfin's display name for an extra named after its owner, e.g.
/// `Trailer` or `Trailer 2`.
pub(crate) fn extra_type_name(t: jf_naming::video::ExtraType) -> &'static str {
    use jf_naming::video::ExtraType as E;
    match t {
        E::Unknown => "Extra",
        E::Clip => "Clip",
        E::Trailer => "Trailer",
        E::BehindTheScenes => "Behind The Scenes",
        E::DeletedScene => "Deleted Scene",
        E::Interview => "Interview",
        E::Scene => "Scene",
        E::Sample => "Sample",
        E::ThemeSong => "Theme Song",
        E::ThemeVideo => "Theme Video",
        E::Featurette => "Featurette",
        E::Short => "Short",
    }
}

/// Jellyfin's `ExtraType` enum name.
pub(crate) fn extra_type_key(t: jf_naming::video::ExtraType) -> &'static str {
    use jf_naming::video::ExtraType as E;
    match t {
        E::Unknown => "Unknown",
        E::Clip => "Clip",
        E::Trailer => "Trailer",
        E::BehindTheScenes => "BehindTheScenes",
        E::DeletedScene => "DeletedScene",
        E::Interview => "Interview",
        E::Scene => "Scene",
        E::Sample => "Sample",
        E::ThemeSong => "ThemeSong",
        E::ThemeVideo => "ThemeVideo",
        E::Featurette => "Featurette",
        E::Short => "Short",
    }
}

/// Last component of a `/`-separated path.
pub(crate) fn fs_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
