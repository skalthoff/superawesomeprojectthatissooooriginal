//! Music folder rules, from upstream's `AlbumParser` and `NamingOptions`.

/// Folder name prefixes that mark one disc of a multi-disc album (`CD1`,
/// `Disc 2`, `Vol. 3`), upstream's `AlbumStackingPrefixes`.
pub const ALBUM_STACKING_PREFIXES: &[&str] = &[
    "cd",
    "digital media",
    "disc",
    "disk",
    "vol",
    "volume",
    "part",
    "act",
];

/// Folders inside an artist folder that group releases rather than being
/// albums themselves, upstream's `ArtistSubfolders`.
pub const ARTIST_SUBFOLDERS: &[&str] = &[
    "albums",
    "broadcasts",
    "bootlegs",
    "compilations",
    "dj-mixes",
    "eps",
    "live",
    "mixtapes",
    "others",
    "remixes",
    "singles",
    "soundtracks",
    "spokenwords",
    "streets",
];

/// Audio extensions that name lists of other files rather than audio. Upstream
/// counts them as audio and creates unplayable tracks for them; we skip them.
const NOT_PLAYABLE: &[&str] = &[".cue", ".pls", ".xsp", ".strm"];

/// Whether `path` is an audio file a music library should hold as a track.
#[must_use]
pub fn is_track(path: &str) -> bool {
    crate::extensions::extension(path).is_some_and(|e| {
        crate::extensions::AUDIO.contains(&e.as_str()) && !NOT_PLAYABLE.contains(&e.as_str())
    })
}

/// Whether a folder name is one of [`ARTIST_SUBFOLDERS`].
#[must_use]
pub fn is_artist_subfolder(name: &str) -> bool {
    ARTIST_SUBFOLDERS
        .iter()
        .any(|s| s.eq_ignore_ascii_case(name))
}

/// Whether the last component of `path` names one disc of a multi-disc
/// album. Port of `AlbumParser.IsMultiPart`.
#[must_use]
pub fn is_multi_part(path: &str) -> bool {
    let name = crate::file_name(path);
    if name.is_empty() {
        return false;
    }
    // Runs of '-', '.', '(', ')' and whitespace become one space.
    let mut cleaned = String::with_capacity(name.len());
    let mut in_run = false;
    for c in name.chars() {
        if matches!(c, '-' | '.' | '(' | ')') || c.is_whitespace() {
            if !in_run {
                cleaned.push(' ');
            }
            in_run = true;
        } else {
            cleaned.push(c);
            in_run = false;
        }
    }
    let trimmed = cleaned.trim_start();
    let lower = trimmed.to_lowercase();
    for prefix in ALBUM_STACKING_PREFIXES {
        let Some(rest) = lower.strip_prefix(prefix) else {
            continue;
        };
        let rest = rest.trim();
        let first = rest.split(' ').next().unwrap_or_default();
        if parses_as_int(first) {
            return true;
        }
    }
    false
}

/// .NET `int.TryParse` with `NumberStyles.Integer`: optional sign, digits,
/// fits in 32 bits.
fn parses_as_int(s: &str) -> bool {
    let digits = s.strip_prefix(['-', '+']).unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && s.parse::<i32>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_disc_folders_match_upstream() {
        // Upstream's MultiDiscAlbumTests.
        let cases = [
            ("", false),
            ("C:/", false),
            ("/home/", false),
            ("blah blah", false),
            ("D:/music/weezer/03 Pinkerton", false),
            ("D:/music/michael jackson/Bad (2012 Remaster)", false),
            ("cd1", true),
            ("disc18", true),
            ("disk10", true),
            ("vol7", true),
            ("volume1", true),
            ("cd 1", true),
            ("disc 1", true),
            ("disk 1", true),
            ("disk", false),
            ("disk ·", false),
            ("disk a", false),
            ("disk volume", false),
            ("disc disc", false),
            ("disk disc 6", false),
            ("cd  - 1", true),
            ("disc- 1", true),
            ("disk - 1", true),
            ("Disc 01 (Hugo Wolf · 24 Lieder)", true),
            ("Disc 04 (Encores and Folk Songs)", true),
            ("Disc04 (Encores and Folk Songs)", true),
            ("Disc 04(Encores and Folk Songs)", true),
            ("Disc04(Encores and Folk Songs)", true),
            (
                "D:/Video/MBTestLibrary/VideoTest/music/.38 special/anth/Disc 2",
                true,
            ),
            (
                "[1985] Opportunities (Let's make lots of money) (1985)",
                false,
            ),
            ("Blah 04(Encores and Folk Songs)", false),
        ];
        for (path, want) in cases {
            assert_eq!(is_multi_part(path), want, "{path}");
        }
    }

    #[test]
    fn tracks_and_subfolders() {
        assert!(is_track("/m/a/01 Song.FLAC"));
        assert!(is_track("/m/a/01 Song.opus"));
        assert!(!is_track("/m/a/album.cue"));
        assert!(!is_track("/m/a/cover.jpg"));
        assert!(is_artist_subfolder("Singles"));
        assert!(!is_artist_subfolder("Single"));
    }
}
