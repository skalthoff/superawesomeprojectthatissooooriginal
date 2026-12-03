//! Directory listing with upstream's ignore rules (`IgnorePatterns`,
//! `CoreResolutionIgnoreRule` and `.ignore` files).

use std::path::Path;

use chrono::{DateTime, Utc};

/// One entry of a directory listing.
#[derive(Debug, Clone)]
pub struct Entry {
    /// Full path, `/`-separated.
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<DateTime<Utc>>,
}

/// Folder names upstream never looks inside (matched case-insensitively).
const IGNORED_DIRS: &[&str] = &[
    "metadata",
    "ps3_update",
    "ps3_vprm",
    "extrafanart",
    "extrathumbs",
    ".actors",
    ".wd_tv",
    "lost+found",
    "subs",
    ".snapshots",
    ".snapshot",
    "temprec",
    "tempsbe",
    "eadir",
    "@eadir",
    "#recycle",
    "@recycle",
    ".@__thumb",
    "$recycle.bin",
    "system volume information",
    ".grab",
    ".zfs",
    "sample",
    "minta",
];

/// Whether upstream's ignore patterns skip this entry.
#[must_use]
pub fn should_ignore(name: &str, is_dir: bool) -> bool {
    if name.starts_with('.') {
        return true;
    }
    let lower = name.to_lowercase();
    if is_dir {
        return IGNORED_DIRS.contains(&lower.as_str()) || lower.ends_with(".trickplay");
    }
    if matches!(lower.as_str(), "small.jpg" | "albumart.jpg" | "thumbs.db") {
        return true;
    }
    let (stem, ext) = match lower.rfind('.') {
        Some(i) => (&lower[..i], &lower[i + 1..]),
        None => (lower.as_str(), ""),
    };
    if matches!(ext, "bts" | "sync" | "trickplay") {
        return true;
    }
    // sample.mkv, movie.sample.mkv (and the Hungarian "minta"), with an
    // extension of one to five characters.
    (1..=5).contains(&ext.len())
        && ["sample", "minta"]
            .iter()
            .any(|w| stem == *w || stem.ends_with(&format!(".{w}")))
}

/// List a directory, skipping ignored entries, sorted by name. A folder
/// that holds a `.ignore` file lists as empty. Unreadable folders also list
/// as empty, with a warning.
#[must_use]
pub fn list(dir: &Path) -> Vec<Entry> {
    if dir.join(".ignore").exists() {
        return Vec::new();
    }
    let read = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(path = %dir.display(), error = %e, "cannot read folder");
            return Vec::new();
        }
    };
    let mut out: Vec<Entry> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            // Follow symlinks, as upstream does.
            let meta = std::fs::metadata(e.path()).ok()?;
            let is_dir = meta.is_dir();
            if should_ignore(&name, is_dir) {
                return None;
            }
            Some(Entry {
                path: e.path().to_str()?.to_owned(),
                name,
                is_dir,
                size: if is_dir { 0 } else { meta.len() },
                modified: meta.modified().ok().map(DateTime::<Utc>::from),
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[cfg(test)]
mod tests {
    use super::should_ignore;

    #[test]
    fn ignore_rules() {
        assert!(should_ignore(".hidden", false));
        assert!(should_ignore("sample.mkv", false));
        assert!(should_ignore("Movie.sample.mkv", false));
        assert!(should_ignore("Sample", true));
        assert!(should_ignore("@eaDir", true));
        assert!(should_ignore("movie.trickplay", true));
        assert!(!should_ignore("Sample Movie.mkv", false));
        assert!(!should_ignore("samples", true));
        assert!(!should_ignore("Movie.mkv", false));
    }
}
