//! Kept segments. Every segment an encode writes stays on disk, so seeking
//! back, rewatching or a second viewer is served without encoding again.
//! When the cache is over its size budget the least recently served
//! segments go first.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use md5::{Digest, Md5};

/// Stable short hash.
#[must_use]
pub fn key(parts: &[&str]) -> String {
    let mut h = Md5::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0]);
    }
    let d = h.finalize();
    d.iter().take(10).map(|b| format!("{b:02x}")).collect()
}

/// Mark a segment as just used.
pub fn touch(path: &Path) {
    if let Ok(f) = std::fs::File::options().append(true).open(path) {
        let _ = f.set_modified(SystemTime::now());
    }
}

/// Is `name` something the cache manages (a segment or an init file)?
fn is_cached_file(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(ext, "ts" | "mp4") && (stem.parse::<u32>().is_ok() || stem.starts_with("init"))
}

/// Delete least recently used segments until the cache under `root` is at
/// most 90% of `budget` bytes. Directories in `busy` (encodes running) are
/// left alone. Returns bytes freed.
pub fn evict(root: &Path, budget: u64, busy: &HashSet<PathBuf>) -> u64 {
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total = 0u64;
    let mut dirs = Vec::new();
    walk(root, 0, &mut dirs, &mut |path, meta| {
        total += meta.len();
        let busy_dir = path.parent().is_some_and(|p| busy.contains(p));
        if !busy_dir {
            let t = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            files.push((t, meta.len(), path.to_owned()));
        }
    });
    if total <= budget {
        return 0;
    }
    let goal = budget / 10 * 9;
    files.sort_by_key(|(t, _, _)| *t);
    let mut freed = 0;
    for (_, len, path) in files {
        if total - freed <= goal {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            freed += len;
        }
    }
    // Drop directories left empty (deepest first).
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        if !busy.contains(&d) {
            let _ = std::fs::remove_dir(&d);
        }
    }
    freed
}

fn walk(
    dir: &Path,
    depth: u32,
    dirs: &mut Vec<PathBuf>,
    f: &mut dyn FnMut(&Path, &std::fs::Metadata),
) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        let Ok(meta) = e.metadata() else { continue };
        if meta.is_dir() {
            dirs.push(path.clone());
            walk(&path, depth + 1, dirs, f);
        } else if e.file_name().to_str().is_some_and(is_cached_file) {
            f(&path, &meta);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn evicts_oldest_first_and_spares_busy_dirs() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a/x");
        let b = root.path().join("b/y");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let now = SystemTime::now();
        for (i, dir) in [(0, &a), (1, &a), (2, &b), (3, &b)] {
            let p = dir.join(format!("{i}.ts"));
            std::fs::write(&p, vec![0u8; 1000]).unwrap();
            let f = std::fs::File::options().append(true).open(&p).unwrap();
            f.set_modified(now - Duration::from_secs(100 - i * 10))
                .unwrap();
        }
        std::fs::write(a.join("notes.txt"), "not ours").unwrap();

        // 4000 bytes, budget 3000: goal 2700, so the two oldest go.
        let freed = evict(root.path(), 3000, &HashSet::new());
        assert_eq!(freed, 2000);
        assert!(!a.join("0.ts").exists() && !a.join("1.ts").exists());
        assert!(b.join("2.ts").exists());
        assert!(a.join("notes.txt").exists());

        // Busy directories are never touched.
        let mut busy = HashSet::new();
        busy.insert(b.clone());
        assert_eq!(evict(root.path(), 100, &busy), 0);
        assert!(b.join("2.ts").exists());
    }

    #[test]
    fn keys_are_stable() {
        assert_eq!(key(&["a", "b"]), key(&["a", "b"]));
        assert_ne!(key(&["a", "b"]), key(&["ab"]));
        assert_eq!(key(&["x"]).len(), 20);
    }
}
