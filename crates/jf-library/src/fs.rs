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

thread_local! {
    /// Folders and files that could not be read during the current scan.
    static ERRORS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn record_error(path: &Path, e: &std::io::Error) {
    tracing::warn!(path = %path.display(), error = %e, "cannot read");
    ERRORS.with(|errs| errs.borrow_mut().push(format!("{}: {e}", path.display())));
}

/// Start collecting read errors on this thread.
pub(crate) fn reset_errors() {
    ERRORS.with(|errs| errs.borrow_mut().clear());
}

/// Read errors collected since [`reset_errors`].
pub(crate) fn take_errors() -> Vec<String> {
    ERRORS.with(|errs| std::mem::take(&mut *errs.borrow_mut()))
}

/// List a directory, skipping ignored entries, sorted by name. A folder
/// that holds a `.ignore` file lists as empty.
///
/// A folder or entry that can't be read lists as empty (or is left out)
/// and the error is recorded: a scan that hit any error must not be used to
/// remove items, since the files are probably still there. Broken symlinks
/// are skipped without an error.
#[must_use]
pub fn list(dir: &Path) -> Vec<Entry> {
    if dir.join(".ignore").exists() {
        return Vec::new();
    }
    let read = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            record_error(dir, &e);
            return Vec::new();
        }
    };
    let mut out: Vec<Entry> = Vec::new();
    for entry in read {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                record_error(dir, &e);
                continue;
            }
        };
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        // Follow symlinks, as upstream does.
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                record_error(&path, &e);
                continue;
            }
        };
        let is_dir = meta.is_dir();
        if should_ignore(&name, is_dir) {
            continue;
        }
        let Some(path) = path.to_str().map(str::to_owned) else {
            continue;
        };
        out.push(Entry {
            path,
            name,
            is_dir,
            size: if is_dir { 0 } else { meta.len() },
            modified: meta.modified().ok().map(DateTime::<Utc>::from),
        });
    }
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
