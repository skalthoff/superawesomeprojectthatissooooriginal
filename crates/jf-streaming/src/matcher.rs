//! Matching Spotify/Tidal tracks to library tracks.
//!
//! In order of trust: the ISRC (the recording's own code), then the
//! MusicBrainz recording ids that MusicBrainz lists for that ISRC, then
//! title + artist + length. Only about a third of a typical library
//! carries ISRCs, so the last two do much of the work.

use std::collections::HashMap;

use jf_core::id::JfId;
use jf_db::AudioMatchRow;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// A track on a service.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExternalTrack {
    pub id: String,
    pub isrc: Option<String>,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: Option<i64>,
}

/// How a match was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Isrc,
    MusicBrainz,
    Fuzzy,
    Manual,
}

impl Method {
    #[must_use]
    pub fn key(self) -> &'static str {
        match self {
            Self::Isrc => "isrc",
            Self::MusicBrainz => "mbid",
            Self::Fuzzy => "fuzzy",
            Self::Manual => "manual",
        }
    }
}

/// A library track found for a service track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Match {
    pub item: JfId,
    pub method: Method,
    /// 0..=1: how sure.
    pub score: f32,
}

/// Lengths further apart than this are different recordings (or edits).
const MAX_LENGTH_DIFF_MS: i64 = 3_000;

struct Entry {
    id: JfId,
    artists: Vec<String>,
    album: Option<String>,
    duration_ms: Option<i64>,
}

/// The library, indexed for matching. Build once per sync run.
pub struct LibraryIndex {
    tracks: HashMap<JfId, ExternalTrack>,
    by_isrc: HashMap<String, JfId>,
    by_recording: HashMap<String, JfId>,
    by_title: HashMap<String, Vec<Entry>>,
}

impl LibraryIndex {
    #[must_use]
    pub fn new(rows: Vec<AudioMatchRow>) -> Self {
        let mut by_isrc = HashMap::new();
        let mut by_recording = HashMap::new();
        let mut by_title: HashMap<String, Vec<Entry>> = HashMap::new();
        let mut tracks = HashMap::with_capacity(rows.len());
        for r in rows {
            tracks.insert(
                r.id,
                ExternalTrack {
                    id: r.id.to_n(),
                    isrc: r.isrc.clone(),
                    title: r.title.clone(),
                    artists: r.artists.clone(),
                    album: r.album.clone(),
                    duration_ms: r.run_time_ticks.map(|t| t / 10_000),
                },
            );
            if let Some(i) = r.isrc.as_deref().and_then(jf_isrc) {
                by_isrc.entry(i).or_insert(r.id);
            }
            if let Some(m) = &r.mb_recording {
                by_recording.entry(m.to_ascii_lowercase()).or_insert(r.id);
            }
            let key = title_key(&r.title);
            if key.is_empty() {
                continue;
            }
            by_title.entry(key).or_default().push(Entry {
                id: r.id,
                artists: r.artists.iter().map(|a| artist_key(a)).collect(),
                album: r.album.as_deref().map(title_key),
                duration_ms: r.run_time_ticks.map(|t| t / 10_000),
            });
        }
        Self {
            tracks,
            by_isrc,
            by_recording,
            by_title,
        }
    }

    /// A library track in the same shape as a service track (its `id` is
    /// the item id), for searching the service.
    #[must_use]
    pub fn track(&self, id: JfId) -> Option<&ExternalTrack> {
        self.tracks.get(&id)
    }

    /// Number of tracks with an ISRC.
    #[must_use]
    pub fn isrc_count(&self) -> usize {
        self.by_isrc.len()
    }

    /// Match by ISRC alone.
    #[must_use]
    pub fn by_isrc(&self, isrc: &str) -> Option<Match> {
        let id = *self.by_isrc.get(&jf_isrc(isrc)?)?;
        Some(Match {
            item: id,
            method: Method::Isrc,
            score: 1.0,
        })
    }

    /// Match by any of the MusicBrainz recordings listed for an ISRC.
    #[must_use]
    pub fn by_recordings(&self, recordings: &[String]) -> Option<Match> {
        recordings.iter().find_map(|r| {
            self.by_recording
                .get(&r.to_ascii_lowercase())
                .map(|&id| Match {
                    item: id,
                    method: Method::MusicBrainz,
                    score: 0.95,
                })
        })
    }

    /// Match by title, artist and length. Several copies of a recording
    /// (an album and a compilation) are all fine; the one on the same
    /// album, then the closest in length, wins.
    #[must_use]
    pub fn fuzzy(&self, t: &ExternalTrack) -> Option<Match> {
        let cands = self.by_title.get(&title_key(&t.title))?;
        let artists: Vec<String> = t.artists.iter().map(|a| artist_key(a)).collect();
        let album = t.album.as_deref().map(title_key);
        let mut best: Option<(i32, i64, &Entry)> = None;
        for c in cands {
            if !artists_overlap(&artists, &c.artists) {
                continue;
            }
            let diff = match (t.duration_ms, c.duration_ms) {
                (Some(a), Some(b)) => (a - b).abs(),
                _ => MAX_LENGTH_DIFF_MS,
            };
            if diff > MAX_LENGTH_DIFF_MS {
                continue;
            }
            let rank = i32::from(album.is_some() && album == c.album);
            if best.is_none_or(|(r, d, _)| (rank, -diff) > (r, -d)) {
                best = Some((rank, diff, c));
            }
        }
        best.map(|(same_album, diff, c)| {
            #[allow(clippy::cast_precision_loss)]
            let closeness = 1.0 - diff as f32 / MAX_LENGTH_DIFF_MS as f32;
            Match {
                item: c.id,
                method: Method::Fuzzy,
                score: 0.6 + 0.2 * closeness + 0.1 * same_album as f32,
            }
        })
    }
}

/// Two tracks are the same recording: same ISRC, or same title, an
/// artist in common and lengths within 3 seconds.
#[must_use]
pub fn same_track(a: &ExternalTrack, b: &ExternalTrack) -> bool {
    if let (Some(x), Some(y)) = (
        a.isrc.as_deref().and_then(jf_isrc),
        b.isrc.as_deref().and_then(jf_isrc),
    ) && x == y
    {
        return true;
    }
    let artists = |t: &ExternalTrack| t.artists.iter().map(|a| artist_key(a)).collect::<Vec<_>>();
    title_key(&a.title) == title_key(&b.title)
        && artists_overlap(&artists(a), &artists(b))
        && match (a.duration_ms, b.duration_ms) {
            (Some(x), Some(y)) => (x - y).abs() <= MAX_LENGTH_DIFF_MS,
            _ => true,
        }
}

/// Canonical ISRC, or `None` when not one.
fn jf_isrc(s: &str) -> Option<String> {
    let v: String = s
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .collect::<String>()
        .to_ascii_uppercase();
    (v.len() == 12 && v.is_ascii()).then_some(v)
}

fn fold(s: &str) -> String {
    s.nfkd()
        .filter(|c| !is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase()
}

/// Words in brackets or after " - " that name a release of the same
/// recording rather than a different one.
const RELEASE_WORDS: &[&str] = &[
    "remaster",
    "remastered",
    "remasterd",
    "deluxe",
    "bonus",
    "single",
    "album version",
    "radio edit",
    "mono",
    "stereo",
    "explicit",
    "clean",
    "original mix",
    "from",
    "feat",
    "featuring",
    "ft",
    "with",
];

fn is_release_note(part: &str) -> bool {
    let p = part.trim();
    RELEASE_WORDS.iter().any(|w| {
        p == *w
            || p.starts_with(&format!("{w} "))
            || p.ends_with(&format!(" {w}"))
            || p.contains(&format!(" {w} "))
    }) || p.chars().all(|c| c.is_ascii_digit() || c.is_whitespace())
}

/// A title reduced for comparison: case, accents, punctuation, "feat."
/// credits and remaster/edition notes removed. "Live", "acoustic",
/// "remix" and the like stay: those are other recordings.
#[must_use]
pub fn title_key(title: &str) -> String {
    let mut t = fold(title);
    // Bracketed notes.
    let mut out = String::with_capacity(t.len());
    let mut depth = 0usize;
    let mut buf = String::new();
    for c in t.chars() {
        match c {
            '(' | '[' => {
                if depth == 0 {
                    buf.clear();
                } else {
                    buf.push(c);
                }
                depth += 1;
            }
            ')' | ']' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if !is_release_note(&buf) {
                        out.push(' ');
                        out.push_str(&buf);
                    }
                } else {
                    buf.push(c);
                }
            }
            _ if depth > 0 => buf.push(c),
            _ => out.push(c),
        }
    }
    t = out;
    // " - 2011 Remaster", " - Radio Edit"
    if let Some((head, tail)) = t.split_once(" - ")
        && is_release_note(tail)
    {
        t = head.to_owned();
    }
    // "song feat. x"
    for marker in [" feat. ", " feat ", " ft. ", " featuring "] {
        if let Some(i) = t.find(marker) {
            t.truncate(i);
        }
    }
    words(&t)
}

/// An artist name reduced for comparison ("The Beatles" = "beatles",
/// "Simon & Garfunkel" = "simon and garfunkel").
#[must_use]
pub fn artist_key(name: &str) -> String {
    let f = fold(name).replace('&', " and ");
    let w = words(&f);
    w.strip_prefix("the ").map_or(w.clone(), str::to_owned)
}

fn words(s: &str) -> String {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Any artist in common. Service credits are often split ("A, B") where
/// tags join them ("A feat. B") or the reverse, so a name contained in
/// the other's joined credits also counts.
fn artists_overlap(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return a.is_empty() && b.is_empty();
    }
    let joined_b = format!(" {} ", b.join(" "));
    let joined_a = format!(" {} ", a.join(" "));
    a.iter()
        .any(|x| !x.is_empty() && joined_b.contains(&format!(" {x} ")))
        || b.iter()
            .any(|x| !x.is_empty() && joined_a.contains(&format!(" {x} ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(title: &str, artist: &str, album: &str, secs: i64) -> AudioMatchRow {
        AudioMatchRow {
            id: JfId::new_random(),
            title: title.into(),
            artists: vec![artist.into()],
            album: Some(album.into()),
            run_time_ticks: Some(secs * 10_000_000),
            isrc: None,
            mb_recording: None,
        }
    }

    fn ext(title: &str, artists: &[&str], album: &str, secs: i64) -> ExternalTrack {
        ExternalTrack {
            id: "x".into(),
            isrc: None,
            title: title.into(),
            artists: artists.iter().map(|&a| a.into()).collect(),
            album: Some(album.into()),
            duration_ms: Some(secs * 1000),
        }
    }

    #[test]
    fn titles_drop_release_notes_but_keep_versions() {
        assert_eq!(
            title_key("Here Comes the Sun - Remastered 2009"),
            "here comes the sun"
        );
        assert_eq!(
            title_key("Here Comes The Sun (2019 Mix)"),
            "here comes the sun 2019 mix"
        );
        assert_eq!(title_key("Hey Jude (Remastered 2015)"), "hey jude");
        assert_eq!(title_key("Señorita (feat. Camila Cabello)"), "senorita");
        assert_eq!(title_key("Song feat. Someone"), "song");
        assert_eq!(title_key("Creep (Acoustic)"), "creep acoustic");
        assert_eq!(title_key("Creep - Live"), "creep live");
        assert_eq!(
            title_key("Bohemian Rhapsody - Remastered 2011"),
            "bohemian rhapsody"
        );
    }

    #[test]
    fn artists_compare_loosely() {
        assert_eq!(artist_key("The Beatles"), "beatles");
        assert_eq!(artist_key("Simon & Garfunkel"), "simon and garfunkel");
        assert_eq!(artist_key("Beyoncé"), "beyonce");
        assert!(artists_overlap(
            &[artist_key("Shawn Mendes"), artist_key("Camila Cabello")],
            &[artist_key("Shawn Mendes feat. Camila Cabello")]
        ));
        assert!(!artists_overlap(
            &[artist_key("Muse")],
            &[artist_key("Blur")]
        ));
    }

    #[test]
    fn isrc_then_recording_then_fuzzy() {
        let mut a = row("Hey Jude", "The Beatles", "1", 431);
        a.isrc = Some("GB-AYE-68-00012".into());
        let mut b = row("Yesterday", "The Beatles", "Help!", 125);
        b.mb_recording = Some("ABC-1".into());
        let (ida, idb) = (a.id, b.id);
        let idx = LibraryIndex::new(vec![a, b]);
        assert_eq!(idx.by_isrc("GBAYE6800012").unwrap().item, ida);
        assert!(idx.by_isrc("GBAYE6800013").is_none());
        let m = idx.by_recordings(&["zzz".into(), "abc-1".into()]).unwrap();
        assert_eq!((m.item, m.method), (idb, Method::MusicBrainz));
        let f = idx
            .fuzzy(&ext(
                "Yesterday - Remastered 2009",
                &["The Beatles"],
                "Help! (Remastered)",
                126,
            ))
            .unwrap();
        assert_eq!((f.item, f.method), (idb, Method::Fuzzy));
    }

    #[test]
    fn fuzzy_needs_artist_and_length() {
        let r = row("Creep", "Radiohead", "Pablo Honey", 238);
        let id = r.id;
        let idx = LibraryIndex::new(vec![r]);
        assert_eq!(
            idx.fuzzy(&ext("Creep", &["Radiohead"], "x", 240))
                .unwrap()
                .item,
            id
        );
        // Different artist (a cover).
        assert!(
            idx.fuzzy(&ext("Creep", &["Stone Temple Pilots"], "x", 238))
                .is_none()
        );
        // Much longer: a live or extended version.
        assert!(idx.fuzzy(&ext("Creep", &["Radiohead"], "x", 270)).is_none());
    }

    #[test]
    fn fuzzy_prefers_same_album_then_closest_length() {
        let comp = row("Africa", "Toto", "Greatest Hits", 295);
        let orig = row("Africa", "Toto", "Toto IV", 296);
        let (_, oid) = (comp.id, orig.id);
        let idx = LibraryIndex::new(vec![comp, orig]);
        let m = idx
            .fuzzy(&ext("Africa", &["TOTO"], "Toto IV", 295))
            .unwrap();
        assert_eq!(m.item, oid);
    }
}
