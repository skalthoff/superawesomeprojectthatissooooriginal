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

/// Is `name` a media segment the cache manages?
fn is_segment(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext,
        "ts" | "mp4" | "mp3" | "aac" | "m4a" | "ogg" | "webm" | "flac" | "wav"
    ) && stem.parse::<u32>().is_ok()
}

/// Is `name` an fMP4 header? Headers are kept as long as any segment in
/// their directory is, since none of those play without one.
fn is_init(name: &str) -> bool {
    name.starts_with("init") && name.ends_with(".mp4")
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
        let segment = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_segment);
        if !busy_dir && segment {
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
    // Headers whose segments are all gone go too.
    for d in &dirs {
        if busy.contains(d) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(d) else {
            continue;
        };
        let names: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .collect();
        if !names.iter().any(|n| is_segment(n)) {
            for n in names.iter().filter(|n| is_init(n)) {
                let p = d.join(n);
                if let Ok(m) = std::fs::metadata(&p) {
                    freed += m.len();
                }
                let _ = std::fs::remove_file(p);
            }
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
        } else if e
            .file_name()
            .to_str()
            .is_some_and(|n| is_segment(n) || is_init(n))
        {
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
        std::fs::write(a.join("init.mp4"), [0u8; 10]).unwrap();
        std::fs::write(b.join("init.mp4"), [0u8; 10]).unwrap();

        // 4020 bytes, budget 3000: goal 2700, so the two oldest segments
        // go, and with them the header no segment needs any more.
        let freed = evict(root.path(), 3000, &HashSet::new());
        assert_eq!(freed, 2010);
        assert!(!a.join("0.ts").exists() && !a.join("1.ts").exists());
        assert!(!a.join("init.mp4").exists());
        assert!(b.join("2.ts").exists());
        // Headers are never evicted ahead of their segments.
        assert!(b.join("init.mp4").exists());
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
