//! A subtitle track as a list of timed cues.

/// .NET ticks per millisecond; Jellyfin positions are in ticks.
pub const TICKS_PER_MS: i64 = 10_000;

/// One subtitle cue.
///
/// `text` holds lines separated by `\n`, with `<i>`, `<b>` and `<u>` for
/// styling; other markup is dropped when parsing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    pub id: String,
    pub start: i64,
    pub end: i64,
    pub text: String,
}

/// A parsed subtitle track.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Track {
    pub cues: Vec<Cue>,
}

impl Track {
    /// Keep the cues for a window of the video, as upstream's
    /// `FilterEvents`, and shift them to start at `start` unless
    /// `keep_timestamps`.
    ///
    /// With `keep_timestamps` (HLS subtitle segments) a cue belongs to the
    /// segment it starts in, so it is not shown twice. Without it (a
    /// player starting part-way through), a cue already on screen at
    /// `start` is kept and clipped.
    pub fn window(&mut self, start: i64, end: Option<i64>, keep_timestamps: bool) {
        let end = end.filter(|e| *e > 0);
        self.cues.retain(|c| {
            let after_start = if keep_timestamps {
                c.start >= start
            } else {
                c.end > start
            };
            let before_end = match end {
                Some(e) if keep_timestamps => c.start < e,
                Some(e) => c.start <= e,
                None => true,
            };
            after_start && before_end
        });
        if !keep_timestamps && start > 0 {
            for c in &mut self.cues {
                c.start = (c.start - start).max(0);
                c.end -= start;
            }
        }
    }

    /// Sort by start time and drop empty cues.
    pub fn tidy(&mut self) {
        self.cues
            .retain(|c| !c.text.trim().is_empty() && c.end >= c.start);
        self.cues.sort_by_key(|c| (c.start, c.end));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cue(start_s: i64, end_s: i64) -> Cue {
        Cue {
            id: String::new(),
            start: start_s * 1000 * TICKS_PER_MS,
            end: end_s * 1000 * TICKS_PER_MS,
            text: "x".into(),
        }
    }

    fn secs(t: &Track) -> Vec<(i64, i64)> {
        t.cues
            .iter()
            .map(|c| (c.start / 10_000_000, c.end / 10_000_000))
            .collect()
    }

    #[test]
    fn seek_window_clips_and_shifts() {
        let mut t = Track {
            cues: vec![cue(1, 3), cue(9, 12), cue(15, 16), cue(30, 31)],
        };
        t.window(10 * 10_000_000, None, false);
        assert_eq!(secs(&t), vec![(0, 2), (5, 6), (20, 21)]);
    }

    #[test]
    fn hls_segments_do_not_repeat_cues() {
        let all = Track {
            cues: vec![cue(1, 3), cue(5, 7), cue(9, 12), cue(10, 11)],
        };
        let mut a = all.clone();
        a.window(0, Some(10 * 10_000_000), true);
        let mut b = all.clone();
        b.window(10 * 10_000_000, Some(20 * 10_000_000), true);
        assert_eq!(secs(&a), vec![(1, 3), (5, 7), (9, 12)]);
        assert_eq!(secs(&b), vec![(10, 11)]);
    }
}
