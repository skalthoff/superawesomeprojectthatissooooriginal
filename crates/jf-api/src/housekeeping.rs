//! File clean-up for the maintenance tasks.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

/// Delete files under `root` last modified more than `age` ago, skipping
/// the top-level directories named in `keep`, then remove directories
/// left empty. Stops early when `cancel` is set. Returns files deleted.
pub fn delete_older_than(root: &Path, age: Duration, keep: &[&str], cancel: &AtomicBool) -> usize {
    let Some(cutoff) = SystemTime::now().checked_sub(age) else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut deleted = 0;
    for e in entries.flatten() {
        let name = e.file_name();
        if keep.iter().any(|k| name.to_str() == Some(*k)) {
            continue;
        }
        deleted += walk_old(&e.path(), cutoff, cancel);
    }
    deleted
}

fn walk_old(path: &Path, cutoff: SystemTime, cancel: &AtomicBool) -> usize {
    if cancel.load(Ordering::Relaxed) {
        return 0;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_dir() {
        let mut n = 0;
        if let Ok(entries) = std::fs::read_dir(path) {
            for e in entries.flatten() {
                n += walk_old(&e.path(), cutoff, cancel);
            }
        }
        // Only succeeds when empty.
        let _ = std::fs::remove_dir(path);
        n
    } else if meta.modified().is_ok_and(|m| m < cutoff) && std::fs::remove_file(path).is_ok() {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletes_old_files_and_spares_kept_dirs() {
        let root = tempfile::tempdir().unwrap();
        let old = SystemTime::now() - Duration::from_secs(40 * 86_400);
        let mk = |rel: &str, t: SystemTime| {
            let p = root.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "x").unwrap();
            std::fs::File::options()
                .append(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        mk("images/a/old.jpg", old);
        mk("images/b/new.jpg", SystemTime::now());
        mk("transcode/x/old.ts", old);
        let n = delete_older_than(
            root.path(),
            Duration::from_secs(30 * 86_400),
            &["transcode"],
            &AtomicBool::new(false),
        );
        assert_eq!(n, 1);
        assert!(!root.path().join("images/a").exists(), "empty dir removed");
        assert!(root.path().join("images/b/new.jpg").exists());
        assert!(root.path().join("transcode/x/old.ts").exists());
    }
}
