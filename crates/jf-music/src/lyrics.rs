//! Lyrics: files next to tracks, and parsing LRC or plain text into
//! Jellyfin's `LyricDto`.

use serde::Serialize;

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

/// 100 ns ticks per second, as .NET counts time.
const TICKS: f64 = 10_000_000.0;

/// Jellyfin's `LyricDto`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Lyrics {
    pub metadata: LyricMetadata,
    pub lyrics: Vec<LyricLine>,
}

/// Jellyfin's `LyricMetadata`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct LyricMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub is_synced: bool,
}

/// Jellyfin's `LyricLine`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct LyricLine {
    pub text: String,
    /// Ticks from the start; `None` in unsynced lyrics.
    pub start: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cues: Option<Vec<LyricCue>>,
}

/// Jellyfin's `LyricLineCue`: one word of enhanced LRC.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct LyricCue {
    /// Character positions in the line's text.
    pub position: usize,
    pub end_position: usize,
    pub start: i64,
    pub end: Option<i64>,
}

/// `mm:ss.xx` (or `hh:mm:ss.xx`) in ticks.
fn time(s: &str) -> Option<i64> {
    let mut secs = 0.0;
    for part in s.trim().split(':') {
        let v: f64 = part.trim().parse().ok()?;
        if v < 0.0 {
            return None;
        }
        secs = secs * 60.0 + v;
    }
    #[allow(clippy::cast_possible_truncation)]
    Some((secs * TICKS).round() as i64)
}

/// Leading `[..]` tags of a line, and the rest.
fn tags(line: &str) -> (Vec<&str>, &str) {
    let mut out = Vec::new();
    let mut rest = line.trim_start();
    while let Some(r) = rest.strip_prefix('[') {
        let Some(end) = r.find(']') else { break };
        out.push(&r[..end]);
        rest = r[end + 1..].trim_start();
    }
    (out, rest)
}

/// Word cues (`<mm:ss.xx>word`) out of a line, and the plain text.
fn cues(text: &str) -> (String, Option<Vec<LyricCue>>) {
    if !text.contains('<') {
        return (text.trim().to_owned(), None);
    }
    let mut plain = String::new();
    let mut out: Vec<LyricCue> = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        let Some(close) = rest[open..].find('>').map(|c| c + open) else {
            break;
        };
        plain.push_str(&rest[..open]);
        let Some(t) = time(&rest[open + 1..close]) else {
            plain.push_str(&rest[open..=close]);
            rest = &rest[close + 1..];
            continue;
        };
        let pos = plain.chars().count();
        if let Some(prev) = out.last_mut() {
            prev.end_position = pos;
            prev.end = Some(t);
        }
        out.push(LyricCue {
            position: pos,
            end_position: pos,
            start: t,
            end: None,
        });
        rest = &rest[close + 1..];
    }
    plain.push_str(rest);
    let len = plain.chars().count();
    if let Some(last) = out.last_mut() {
        last.end_position = len;
    }
    // A trailing time with no word after it only ends the previous one.
    if out.last().is_some_and(|c| c.position == len) && out.len() > 1 {
        out.pop();
    }
    let trimmed = plain.trim_end().to_owned();
    (trimmed, (!out.is_empty()).then_some(out))
}

/// Parse LRC (with metadata, several times per line, word cues) or, if no
/// line carries a time, plain text.
#[must_use]
pub fn parse(content: &str) -> Lyrics {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut meta = LyricMetadata::default();
    let mut timed: Vec<LyricLine> = Vec::new();
    let mut plain: Vec<LyricLine> = Vec::new();
    for raw in content.lines() {
        let (tags, text) = tags(raw);
        let mut times = Vec::new();
        for t in &tags {
            if let Some(ticks) = time(t) {
                times.push(ticks);
            } else if let Some((k, v)) = t.split_once(':') {
                let v = v.trim().to_owned();
                match k.trim().to_ascii_lowercase().as_str() {
                    "ar" => meta.artist = Some(v),
                    "al" => meta.album = Some(v),
                    "ti" => meta.title = Some(v),
                    "au" => meta.author = Some(v),
                    "by" => meta.by = Some(v),
                    "re" | "tool" => meta.creator = Some(v),
                    "ve" => meta.version = Some(v),
                    "length" => meta.length = time(&v),
                    "offset" => {
                        // Milliseconds.
                        meta.offset = v.parse::<i64>().ok().map(|ms| ms * 10_000);
                    }
                    _ => {}
                }
            }
        }
        if times.is_empty() {
            if tags.is_empty() {
                plain.push(LyricLine {
                    text: raw.trim().to_owned(),
                    start: None,
                    cues: None,
                });
            }
            continue;
        }
        let (text, cues) = cues(text);
        for t in times {
            timed.push(LyricLine {
                text: text.clone(),
                start: Some(t),
                cues: cues.clone(),
            });
        }
    }
    if timed.is_empty() {
        // Drop leading and trailing blank lines.
        while plain.first().is_some_and(|l| l.text.is_empty()) {
            plain.remove(0);
        }
        while plain.last().is_some_and(|l| l.text.is_empty()) {
            plain.pop();
        }
        return Lyrics {
            metadata: meta,
            lyrics: plain,
        };
    }
    // Upstream's offset moves lines earlier when positive.
    if let Some(o) = meta.offset {
        for l in &mut timed {
            l.start = l.start.map(|s| (s - o).max(0));
        }
    }
    timed.sort_by_key(|l| l.start);
    meta.is_synced = true;
    Lyrics {
        metadata: meta,
        lyrics: timed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc() {
        let l = parse(
            "\u{feff}[ar:Weezer]\n[ti:Song]\n[length: 03:20]\n[00:12.50]First line\n[00:10.00][00:20.00]Chorus\n\n[01:02.3]Last",
        );
        assert!(l.metadata.is_synced);
        assert_eq!(l.metadata.artist.as_deref(), Some("Weezer"));
        assert_eq!(l.metadata.length, Some(2_000_000_000));
        let lines: Vec<(&str, Option<i64>)> = l
            .lyrics
            .iter()
            .map(|x| (x.text.as_str(), x.start))
            .collect();
        assert_eq!(
            lines,
            [
                ("Chorus", Some(100_000_000)),
                ("First line", Some(125_000_000)),
                ("Chorus", Some(200_000_000)),
                ("Last", Some(623_000_000)),
            ]
        );
    }

    #[test]
    fn enhanced_lrc_and_offset() {
        let l = parse("[offset:500]\n[00:01.00]<00:01.00>Hello <00:01.50>world<00:02.00>");
        let line = &l.lyrics[0];
        assert_eq!(line.text, "Hello world");
        assert_eq!(line.start, Some(5_000_000));
        let c = line.cues.as_ref().unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].position, c[0].end_position), (0, 6));
        assert_eq!((c[0].start, c[0].end), (10_000_000, Some(15_000_000)));
        assert_eq!(
            (c[1].position, c[1].end_position, c[1].end),
            (6, 11, Some(20_000_000))
        );
    }

    #[test]
    fn plain_text() {
        let l = parse("\nOne\n\nTwo\n\n");
        assert!(!l.metadata.is_synced);
        let lines: Vec<&str> = l.lyrics.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(lines, ["One", "", "Two"]);
        assert!(l.lyrics.iter().all(|x| x.start.is_none()));
        let json = serde_json::to_value(&l).unwrap();
        assert_eq!(json["Lyrics"][0]["Text"], "One");
        assert!(json["Lyrics"][0]["Start"].is_null());
        assert_eq!(json["Metadata"]["IsSynced"], false);
    }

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
