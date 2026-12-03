//! Finding the longest stretch of shared audio between two fingerprints,
//! the approach Intro Skipper uses.
//!
//! 1. Points that appear exactly in both suggest an alignment (shift).
//! 2. For the most-voted shifts, points closer than a few bits count as
//!    matching.
//! 3. The longest run of matching points, allowing short gaps, is the
//!    shared audio.

use std::collections::HashMap;

use crate::fingerprint::SECONDS_PER_POINT;

/// Tuning, with Intro Skipper's defaults.
#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// Bits two points may differ by and still match.
    pub max_bit_difference: u32,
    /// Seconds of non-matching audio a run may bridge.
    pub max_gap: f64,
    /// Shortest run accepted, in seconds.
    pub min_length: f64,
    /// Longest run accepted, in seconds.
    pub max_length: f64,
    /// How many candidate shifts to check.
    pub max_shifts: usize,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            max_bit_difference: 6,
            max_gap: 3.5,
            min_length: 15.0,
            max_length: 180.0,
            max_shifts: 32,
        }
    }
}

/// A shared stretch: seconds from the start of each fingerprint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Match {
    pub a_start: f64,
    pub a_end: f64,
    pub b_start: f64,
    pub b_end: f64,
}

impl Match {
    #[must_use]
    pub fn length(&self) -> f64 {
        self.a_end - self.a_start
    }
}

#[allow(clippy::cast_precision_loss, reason = "point indexes are small")]
fn secs(points: usize) -> f64 {
    points as f64 * SECONDS_PER_POINT
}

/// The longest shared stretch of `a` and `b`, if one is long enough.
#[must_use]
pub fn best_match(a: &[u32], b: &[u32], p: &Params) -> Option<Match> {
    if a.is_empty() || b.is_empty() {
        return None;
    }
    // Shift votes from exact matches, via an index of b's points.
    let mut index: HashMap<u32, Vec<usize>> = HashMap::new();
    for (j, v) in b.iter().enumerate() {
        index.entry(*v).or_default().push(j);
    }
    let mut votes: HashMap<isize, usize> = HashMap::new();
    for (i, v) in a.iter().enumerate() {
        if let Some(js) = index.get(v) {
            // Long runs of one value (silence) say little about alignment.
            if js.len() > 16 {
                continue;
            }
            for j in js {
                #[allow(clippy::cast_possible_wrap, reason = "fingerprint lengths are small")]
                let shift = *j as isize - i as isize;
                *votes.entry(shift).or_default() += 1;
            }
        }
    }
    let mut shifts: Vec<(isize, usize)> = votes.into_iter().filter(|(_, n)| *n >= 2).collect();
    shifts.sort_by(|x, y| y.1.cmp(&x.1).then(x.0.cmp(&y.0)));
    shifts.truncate(p.max_shifts);

    let mut best: Option<Match> = None;
    for (shift, _) in shifts {
        if let Some(m) = run_at(a, b, shift, p)
            && best.is_none_or(|bm| m.length() > bm.length())
        {
            best = Some(m);
        }
    }
    best
}

/// The longest run of matching points with `b` shifted by `shift`.
fn run_at(a: &[u32], b: &[u32], shift: isize, p: &Params) -> Option<Match> {
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "small, positive"
    )]
    let gap = (p.max_gap / SECONDS_PER_POINT).ceil() as usize;
    let matches_at = |i: usize| -> bool {
        i.checked_add_signed(shift)
            .and_then(|j| b.get(j))
            .is_some_and(|bj| (a[i] ^ bj).count_ones() <= p.max_bit_difference)
    };
    let matching: Vec<usize> = (0..a.len()).filter(|&i| matches_at(i)).collect();
    let mut best: Option<(usize, usize)> = None;
    let mut run_start = None;
    let mut prev = 0;
    for &i in &matching {
        match run_start {
            Some(_) if i - prev <= gap => {}
            _ => run_start = Some(i),
        }
        prev = i;
        let s = run_start.unwrap_or(i);
        if best.is_none_or(|(bs, be)| i - s > be - bs) {
            best = Some((s, i));
        }
    }
    let (s, e) = best?;
    let len = secs(e + 1 - s);
    if len < p.min_length || len > p.max_length {
        return None;
    }
    let bs = s.checked_add_signed(shift)?;
    let be = e.checked_add_signed(shift)?;
    Some(Match {
        a_start: secs(s),
        a_end: secs(e + 1),
        b_start: secs(bs),
        b_end: secs(be + 1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A deterministic pseudo-random sequence.
    fn noise(seed: u64, n: usize) -> Vec<u32> {
        let mut x = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (0..n)
            .map(|_| {
                x = x
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (x >> 32) as u32
            })
            .collect()
    }

    #[test]
    fn finds_shared_theme_at_different_offsets() {
        // A 40 s theme: 10 s into episode A, 70 s into episode B, with a few
        // bits of noise flipped in B's copy.
        let theme = noise(7, 323);
        let mut a = noise(1, 81);
        a.extend(&theme);
        a.extend(noise(2, 1000));
        let mut b = noise(3, 565);
        b.extend(
            theme
                .iter()
                .enumerate()
                .map(|(i, v)| if i % 3 == 0 { v ^ 0b101 } else { *v }),
        );
        b.extend(noise(4, 800));
        let m = best_match(&a, &b, &Params::default()).unwrap();
        assert!((m.a_start - 10.0).abs() < 0.2, "{m:?}");
        assert!((m.b_start - 70.0).abs() < 0.2, "{m:?}");
        assert!((m.length() - 40.0).abs() < 0.3, "{m:?}");
    }

    #[test]
    fn unrelated_audio_has_no_match() {
        assert!(best_match(&noise(1, 2000), &noise(2, 2000), &Params::default()).is_none());
    }

    #[test]
    fn too_short_is_ignored() {
        let theme = noise(9, 60); // ~7 s
        let mut a = noise(1, 100);
        a.extend(&theme);
        let mut b = theme.clone();
        b.extend(noise(2, 100));
        assert!(best_match(&a, &b, &Params::default()).is_none());
    }
}
