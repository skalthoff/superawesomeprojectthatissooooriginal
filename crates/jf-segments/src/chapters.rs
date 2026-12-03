//! Segments from chapter names: many releases mark `Opening`, `Intro`,
//! `Recap` or `Credits` as chapters, which is exact and free.

use jf_core::media::Chapter;

use crate::{Segment, SegmentKind, TICKS_PER_SECOND};

/// What a chapter's name says it is.
#[must_use]
pub fn classify(name: &str) -> Option<SegmentKind> {
    let n = name.trim().to_lowercase();
    let n = n.trim_matches(|c: char| !c.is_alphanumeric() && c != ' ');
    let words: Vec<&str> = n.split_whitespace().collect();
    let has = |w: &str| words.contains(&w);
    let starts = |p: &str| n.starts_with(p);
    // Order matters: "opening credits" is an intro, "preview of next
    // episode" a preview.
    if starts("previously") || has("recap") || starts("last time") || has("summary") {
        Some(SegmentKind::Recap)
    } else if starts("opening")
        || has("intro")
        || has("introduction")
        || n == "op"
        || starts("op ")
        || has("theme") && !has("end")
        || starts("title sequence")
        || starts("main title")
    {
        Some(SegmentKind::Intro)
    } else if has("preview") || starts("next episode") || starts("next time") || starts("coming up")
    {
        Some(SegmentKind::Preview)
    } else if has("credits")
        || has("credit")
        || has("ending")
        || has("outro")
        || n == "ed"
        || starts("ed ")
        || starts("end titles")
        || starts("closing")
    {
        Some(SegmentKind::Outro)
    } else {
        None
    }
}

/// Segments from chapter marks. Each named chapter runs to the next one
/// (or the end). Implausible lengths (an "Intro" chapter of 20 minutes,
/// usually a mislabelled first chapter) are ignored.
#[must_use]
pub fn segments(chapters: &[Chapter], runtime_ticks: i64) -> Vec<Segment> {
    let mut sorted: Vec<&Chapter> = chapters.iter().collect();
    sorted.sort_by_key(|c| c.start_position_ticks);
    let mut out: Vec<Segment> = Vec::new();
    for (i, c) in sorted.iter().enumerate() {
        let Some(kind) = c.name.as_deref().and_then(classify) else {
            continue;
        };
        let start = c.start_position_ticks.max(0);
        let end = sorted
            .get(i + 1)
            .map_or(runtime_ticks, |n| n.start_position_ticks)
            .min(runtime_ticks.max(start));
        let len = (end - start) / TICKS_PER_SECOND;
        let plausible = match kind {
            SegmentKind::Intro | SegmentKind::Recap | SegmentKind::Preview => {
                (3..=300).contains(&len)
            }
            SegmentKind::Outro => (3..=900).contains(&len),
            _ => false,
        };
        if !plausible {
            continue;
        }
        // Adjacent chapters of one kind ("Credits", "Credits (cont.)").
        if let Some(last) = out.last_mut()
            && last.kind == kind
            && last.end == start
        {
            last.end = end;
            continue;
        }
        out.push(Segment { kind, start, end });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for (n, k) in [
            ("Opening", Some(SegmentKind::Intro)),
            ("Opening Credits", Some(SegmentKind::Intro)),
            ("Intro", Some(SegmentKind::Intro)),
            ("OP", Some(SegmentKind::Intro)),
            ("Previously On", Some(SegmentKind::Recap)),
            ("Recap", Some(SegmentKind::Recap)),
            ("End Credits", Some(SegmentKind::Outro)),
            ("ED", Some(SegmentKind::Outro)),
            ("Ending", Some(SegmentKind::Outro)),
            ("Preview", Some(SegmentKind::Preview)),
            ("Next Episode Preview", Some(SegmentKind::Preview)),
            ("Chapter 3", None),
            ("Part A", None),
            ("Introduction to Physics", Some(SegmentKind::Intro)),
        ] {
            assert_eq!(classify(n), k, "{n}");
        }
    }

    #[test]
    fn from_chapters() {
        let s = TICKS_PER_SECOND;
        let ch = |t: i64, n: &str| Chapter {
            start_position_ticks: t * s,
            name: Some(n.into()),
        };
        let chapters = vec![
            ch(0, "Recap"),
            ch(45, "Opening"),
            ch(135, "Part A"),
            ch(1300, "Ending"),
            ch(1390, "Preview"),
        ];
        let got = segments(&chapters, 1420 * s);
        assert_eq!(
            got,
            vec![
                Segment {
                    kind: SegmentKind::Recap,
                    start: 0,
                    end: 45 * s
                },
                Segment {
                    kind: SegmentKind::Intro,
                    start: 45 * s,
                    end: 135 * s
                },
                Segment {
                    kind: SegmentKind::Outro,
                    start: 1300 * s,
                    end: 1390 * s
                },
                Segment {
                    kind: SegmentKind::Preview,
                    start: 1390 * s,
                    end: 1420 * s
                },
            ]
        );
        // A 20-minute "Intro" is a mislabel.
        assert!(segments(&[ch(0, "Intro"), ch(1200, "B")], 2400 * s).is_empty());
    }
}
