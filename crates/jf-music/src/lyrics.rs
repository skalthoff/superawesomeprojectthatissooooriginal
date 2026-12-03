//! Lyrics files next to tracks.

/// Lyrics file extensions in order of preference: timed LRC first.
pub const LYRIC_EXTENSIONS: &[&str] = &["lrc", "elrc", "txt"];

/// The lyrics file for a track among the file names in its folder:
/// `<stem>.lrc`, `<stem>.elrc` or `<stem>.txt`, also with a language
/// suffix (`<stem>.en.lrc`). Matching ignores case.
#[must_use]
pub fn find_sidecar<'a>(track_stem: &str, names: &'a [String]) -> Option<&'a str> {
    let stem = track_stem.to_lowercase();
    let mut best: Option<(usize, bool, &str)> = None;
    for name in names {
        let lower = name.to_lowercase();
        let Some((base, ext)) = lower.rsplit_once('.') else {
            continue;
        };
        let Some(rank) = LYRIC_EXTENSIONS.iter().position(|e| *e == ext) else {
            continue;
        };
        let exact = base == stem;
        let with_lang = base
            .strip_prefix(&stem)
            .and_then(|r| r.strip_prefix('.'))
            .is_some_and(|lang| !lang.is_empty() && !lang.contains('.'));
        if !exact && !with_lang {
            continue;
        }
        // Prefer the better extension, then an exact name.
        let candidate = (rank, !exact, name.as_str());
        if best.is_none_or(|b| (candidate.0, candidate.1) < (b.0, b.1)) {
            best = Some(candidate);
        }
    }
    best.map(|b| b.2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecars() {
        let names: Vec<String> = [
            "01 Song.flac",
            "01 Song.txt",
            "01 Song.en.lrc",
            "01 Song (live).lrc",
            "02 Other.LRC",
            "notes.txt",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(find_sidecar("01 Song", &names), Some("01 Song.en.lrc"));
        assert_eq!(find_sidecar("02 Other", &names), Some("02 Other.LRC"));
        assert_eq!(find_sidecar("03 None", &names), None);
        let only_txt: Vec<String> = vec!["a.txt".into()];
        assert_eq!(find_sidecar("a", &only_txt), Some("a.txt"));
    }
}
