//! Joining a copy's GOP files into the segments of the keyframe grid.
//!
//! ffmpeg's HLS muxer, copying video, can only cut at keyframes, and
//! where it cuts depends on where it started; so a remux is cut at every
//! keyframe (`hls_time` 0) and the GOPs are joined here, at the grid's
//! keyframes. Both TS and fMP4 segments join by plain concatenation:
//! TS packets are self-delimiting, and an fMP4 segment is any run of
//! `moof`/`mdat` pairs after the shared header.
//!
//! The muxer's playlist gives each GOP's length. The first GOP starts at
//! the keyframe `Layout::copy_entry` aimed for, or, should ffmpeg have
//! landed elsewhere, at a neighbour: the one from which the GOPs reach
//! the first segment's keyframe exactly. A GOP boundary that misses a cut
//! of the grid by more than [`TOLERANCE`] means the file's index doesn't
//! match its contents, and the remux fails.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::segments::Layout;

/// How far a GOP boundary may be from a cut: Matroska timestamps are
/// usually whole milliseconds, and playlist lengths have six decimals.
const TOLERANCE: f64 = 0.002;

/// One copy's joining state.
#[derive(Debug)]
pub struct Joiner {
    layout: Layout,
    /// The GOP files and the muxer's playlist.
    gops: PathBuf,
    playlist: PathBuf,
    /// Where segments go.
    out: PathBuf,
    ext: &'static str,
    /// The next segment to write.
    next: u32,
    /// Where the first GOP may start, most likely first.
    candidates: Vec<f64>,
    /// The first GOP not yet used, and its start in source seconds (once
    /// known).
    gop: usize,
    gop_time: Option<f64>,
}

impl Joiner {
    /// For a copy started at segment `start`, writing GOP files to `gops`
    /// with its playlist at `playlist`.
    #[must_use]
    pub fn new(
        layout: &Layout,
        start: u32,
        gops: PathBuf,
        playlist: PathBuf,
        out: PathBuf,
        ext: &'static str,
    ) -> Self {
        let mut candidates = layout.copy_candidates(start);
        if candidates.is_empty() {
            candidates.push(0.0);
        }
        Self {
            layout: layout.clone(),
            gops,
            playlist,
            out,
            ext,
            next: start,
            gop: 0,
            gop_time: (start == 0).then(|| candidates[0]),
            candidates,
        }
    }

    fn gop_path(&self, i: usize) -> PathBuf {
        self.gops.join(format!("{i}.{}", self.ext))
    }

    /// Write every segment the listed GOPs complete. `finished`: ffmpeg
    /// exited cleanly, so the last GOP listed is the end of the file.
    ///
    /// # Errors
    /// If GOPs don't line up with the grid, or on a file error.
    pub fn step(&mut self, finished: bool) -> Result<(), String> {
        let lengths = match std::fs::read_to_string(&self.playlist) {
            Ok(p) => gop_lengths(&p),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        let count = self.layout.count();
        if self.gop_time.is_none() {
            match self.anchor(&lengths)? {
                Some(t) => self.gop_time = Some(t),
                None => return Ok(()),
            }
        }
        let Some(mut gop_time) = self.gop_time else {
            return Ok(());
        };
        let r = self.write_segments(&lengths, &mut gop_time, count, finished);
        self.gop_time = Some(gop_time);
        r
    }

    /// Where the first GOP starts: the first candidate from which the GOPs
    /// reach segment `next`'s keyframe. `None` until enough are listed.
    fn anchor(&self, lengths: &[f64]) -> Result<Option<f64>, String> {
        let target = self.layout.start(self.next);
        let mut waiting = false;
        for &a in &self.candidates {
            let mut t = a;
            let mut hit = (t - target).abs() <= TOLERANCE;
            for l in lengths {
                if hit || t > target + TOLERANCE {
                    break;
                }
                t += l;
                hit = (t - target).abs() <= TOLERANCE;
            }
            if hit {
                return Ok(Some(a));
            }
            waiting |= t < target - TOLERANCE;
        }
        if waiting {
            return Ok(None);
        }
        let first = lengths.first().copied().unwrap_or(0.0);
        Err(format!(
            "remux: no GOPs line up with segment {} at {target:.3}s (first GOP {first:.3}s long, tried starts {:?})",
            self.next, self.candidates
        ))
    }

    fn write_segments(
        &mut self,
        lengths: &[f64],
        gop_time: &mut f64,
        count: u32,
        finished: bool,
    ) -> Result<(), String> {
        while self.next < count {
            let start = self.layout.start(self.next);
            // GOPs before the segment: the copy's run-up.
            while self.gop < lengths.len() && *gop_time < start - TOLERANCE {
                let _ = std::fs::remove_file(self.gop_path(self.gop));
                *gop_time += lengths[self.gop];
                self.gop += 1;
            }
            if self.gop >= lengths.len() {
                return Ok(());
            }
            // Segment 0 starts at the file's first keyframe, which may be
            // a little after zero.
            if *gop_time > start + TOLERANCE && !(self.next == 0 && self.gop == 0) {
                return Err(misaligned(self.next, start, *gop_time));
            }
            let last = self.next + 1 == count;
            let end = if last {
                f64::INFINITY
            } else {
                self.layout.start(self.next + 1)
            };
            let mut j = self.gop;
            let mut t = *gop_time;
            while j < lengths.len() && t < end - TOLERANCE {
                t += lengths[j];
                j += 1;
            }
            let complete = if last {
                finished
            } else if t < end - TOLERANCE {
                false
            } else if t > end + TOLERANCE {
                return Err(misaligned(self.next + 1, end, t));
            } else {
                true
            };
            if !complete {
                return Ok(());
            }
            let seg = self.out.join(format!("{}.{}", self.next, self.ext));
            // Another encode may have made it already; keep that one.
            if !seg.exists() {
                self.join(self.gop..j, &seg).map_err(|e| e.to_string())?;
            }
            for i in self.gop..j {
                let _ = std::fs::remove_file(self.gop_path(i));
            }
            self.gop = j;
            *gop_time = t;
            self.next += 1;
        }
        Ok(())
    }

    fn join(&self, gops: std::ops::Range<usize>, seg: &Path) -> io::Result<()> {
        let tmp = seg.with_extension(format!("{}.joining", self.ext));
        {
            let mut f = io::BufWriter::new(std::fs::File::create(&tmp)?);
            for i in gops {
                let mut g = std::fs::File::open(self.gop_path(i))?;
                io::copy(&mut g, &mut f)?;
            }
            f.flush()?;
        }
        std::fs::rename(&tmp, seg)
    }
}

fn misaligned(n: u32, cut: f64, got: f64) -> String {
    format!(
        "remux: segment {n} should start at a keyframe at {cut:.3}s but the copy has one at {got:.3}s"
    )
}

/// The lengths of the GOPs an HLS playlist lists, in order.
fn gop_lengths(playlist: &str) -> Vec<f64> {
    playlist
        .lines()
        .filter_map(|l| l.strip_prefix("#EXTINF:"))
        .filter_map(|l| l.split(',').next()?.trim().parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn playlist(lengths: &[f64], done: bool) -> String {
        let mut s = String::from("#EXTM3U\n#EXT-X-VERSION:3\n");
        for (i, l) in lengths.iter().enumerate() {
            s.push_str(&format!("#EXTINF:{l:.6},\n{i}.ts\n"));
        }
        if done {
            s.push_str("#EXT-X-ENDLIST\n");
        }
        s
    }

    fn setup(lengths: &[f64], start: u32) -> (tempfile::TempDir, Joiner) {
        let dir = tempfile::tempdir().unwrap();
        let kf = [0.0, 1.71, 3.42, 5.13, 6.84, 8.55, 10.26];
        let layout = Layout::keyframes(12.0, &kf, 3.0);
        let gops = dir.path().join("gop-0");
        std::fs::create_dir_all(&gops).unwrap();
        let j = Joiner::new(
            &layout,
            start,
            gops.clone(),
            dir.path().join("job.m3u8"),
            dir.path().to_owned(),
            "ts",
        );
        for i in 0..lengths.len() {
            std::fs::write(gops.join(format!("{i}.ts")), format!("[{i}]")).unwrap();
        }
        (dir, j)
    }

    #[test]
    fn joins_gops_at_the_grid() {
        // Cuts at 0, 3.42, 6.84, 10.26.
        let gops = [1.71; 7];
        let (dir, mut j) = setup(&gops, 0);
        let p = dir.path();
        std::fs::write(p.join("job.m3u8"), playlist(&gops[..3], false)).unwrap();
        j.step(false).unwrap();
        assert_eq!(std::fs::read_to_string(p.join("0.ts")).unwrap(), "[0][1]");
        assert!(!p.join("1.ts").exists());
        assert!(!p.join("gop-0/0.ts").exists());
        std::fs::write(p.join("job.m3u8"), playlist(&gops, true)).unwrap();
        j.step(false).unwrap();
        assert_eq!(std::fs::read_to_string(p.join("2.ts")).unwrap(), "[4][5]");
        // The last segment waits for the end of the file.
        assert!(!p.join("3.ts").exists());
        j.step(true).unwrap();
        assert_eq!(std::fs::read_to_string(p.join("3.ts")).unwrap(), "[6]");
    }

    #[test]
    fn skips_the_run_up_after_a_seek() {
        // Segment 2 starts at 6.84; the copy starts at 5.13.
        let gops = [1.71; 4];
        let (dir, mut j) = setup(&gops, 2);
        let p = dir.path();
        std::fs::write(p.join("job.m3u8"), playlist(&gops, false)).unwrap();
        j.step(false).unwrap();
        assert!(!p.join("gop-0/0.ts").exists());
        assert_eq!(std::fs::read_to_string(p.join("2.ts")).unwrap(), "[1][2]");
    }

    #[test]
    fn finds_where_ffmpeg_really_started() {
        // Cuts at 0, 3.2, 6.5, 9.9. For segment 2 the copy aims at 4.0,
        // but ffmpeg began at 3.2.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let layout = Layout::keyframes(12.0, &[0.0, 1.0, 3.2, 4.0, 6.5, 7.0, 9.9], 3.0);
        assert_eq!(layout.copy_entry(2).map(|e| e.0), Some(4.0));
        let gops = [0.8, 2.5, 0.5, 2.9, 2.1];
        std::fs::create_dir_all(p.join("gop-2")).unwrap();
        for i in 0..gops.len() {
            std::fs::write(p.join(format!("gop-2/{i}.ts")), format!("[{i}]")).unwrap();
        }
        let mut j = Joiner::new(
            &layout,
            2,
            p.join("gop-2"),
            p.join("job.m3u8"),
            p.to_owned(),
            "ts",
        );
        std::fs::write(p.join("job.m3u8"), playlist(&gops[..1], false)).unwrap();
        j.step(false).unwrap();
        assert!(p.join("gop-2/0.ts").exists());
        std::fs::write(p.join("job.m3u8"), playlist(&gops, false)).unwrap();
        j.step(false).unwrap();
        assert_eq!(std::fs::read_to_string(p.join("2.ts")).unwrap(), "[2][3]");
    }

    #[test]
    fn misaligned_gops_fail() {
        let gops = [1.71, 1.8, 1.71];
        let (dir, mut j) = setup(&gops, 0);
        std::fs::write(dir.path().join("job.m3u8"), playlist(&gops, false)).unwrap();
        assert!(j.step(false).is_err());
    }
}
