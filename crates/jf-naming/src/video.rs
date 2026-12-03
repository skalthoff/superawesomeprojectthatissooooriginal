//! Video files: title, year and extra type from a path. Ported from
//! `VideoResolver`, `ExtraRuleResolver` and `PathExtensions.GetAttributeValue`.

use crate::{clean, extensions};

/// Kinds of extra material, as upstream's `ExtraType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExtraType {
    Unknown,
    Clip,
    Trailer,
    BehindTheScenes,
    DeletedScene,
    Interview,
    Scene,
    Sample,
    ThemeSong,
    ThemeVideo,
    Featurette,
    Short,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RuleKind {
    DirectoryName,
    Filename,
    Suffix,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Media {
    Video,
    Audio,
}

use ExtraType as E;
use Media::{Audio, Video};
use RuleKind::{DirectoryName as Dir, Filename as File, Suffix};

/// Upstream's `VideoExtraRules`, in order; the first match wins.
const RULES: &[(ExtraType, RuleKind, &str, Media)] = &[
    (E::Trailer, Dir, "trailers", Video),
    (E::ThemeVideo, Dir, "backdrops", Video),
    (E::ThemeSong, Dir, "theme-music", Audio),
    (E::BehindTheScenes, Dir, "behind the scenes", Video),
    (E::DeletedScene, Dir, "deleted scenes", Video),
    (E::Interview, Dir, "interviews", Video),
    (E::Scene, Dir, "scenes", Video),
    (E::Sample, Dir, "samples", Video),
    (E::Sample, Dir, "sample", Video),
    (E::Short, Dir, "shorts", Video),
    (E::Featurette, Dir, "featurettes", Video),
    (E::Unknown, Dir, "extras", Video),
    (E::Unknown, Dir, "extra", Video),
    (E::Unknown, Dir, "other", Video),
    (E::Clip, Dir, "clips", Video),
    (E::Trailer, File, "trailer", Video),
    (E::Sample, File, "sample", Video),
    (E::ThemeSong, File, "theme", Audio),
    (E::Trailer, Suffix, "-trailer", Video),
    (E::Trailer, Suffix, ".trailer", Video),
    (E::Trailer, Suffix, "_trailer", Video),
    (E::Trailer, Suffix, "- trailer", Video),
    (E::Sample, Suffix, "-sample", Video),
    (E::Sample, Suffix, ".sample", Video),
    (E::Sample, Suffix, "_sample", Video),
    (E::Sample, Suffix, "- sample", Video),
    (E::Scene, Suffix, "-scene", Video),
    (E::Clip, Suffix, "-clip", Video),
    (E::Interview, Suffix, "-interview", Video),
    (E::BehindTheScenes, Suffix, "-behindthescenes", Video),
    (E::DeletedScene, Suffix, "-deleted", Video),
    (E::DeletedScene, Suffix, "-deletedscene", Video),
    (E::Featurette, Suffix, "-featurette", Video),
    (E::Short, Suffix, "-short", Video),
    (E::Unknown, Suffix, "-extra", Video),
    (E::Unknown, Suffix, "-other", Video),
];

/// The extra-type folder names (`trailers`, `extras`, ...), for scanners
/// that need to skip or attach those folders.
pub fn extra_folder(name: &str) -> Option<ExtraType> {
    RULES
        .iter()
        .find(|(_, kind, token, _)| *kind == Dir && token.eq_ignore_ascii_case(name))
        .map(|(t, ..)| *t)
}

fn split_dir(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => ("", path),
    }
}

fn stem(file_name: &str) -> &str {
    match file_name.rfind('.') {
        Some(i) if i > 0 => &file_name[..i],
        _ => file_name,
    }
}

fn ends_with_ignore_case(s: &str, suffix: &str) -> bool {
    s.len() >= suffix.len()
        && s.is_char_boundary(s.len() - suffix.len())
        && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// Which kind of extra `path` is, if any. Folders named like extras are
/// only treated as such when they are not the library root itself.
#[must_use]
pub fn extra_type(path: &str, library_root: Option<&str>) -> Option<ExtraType> {
    let is_audio = extensions::is_audio(path);
    let is_video = extensions::is_video(path);
    let (dir, file_name) = split_dir(path);
    let stem = stem(file_name);
    let trimmed = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    let dir_name = split_dir(dir).1;

    RULES.iter().find_map(|&(t, kind, token, media)| {
        if (media == Audio && !is_audio) || (media == Video && !is_video) {
            return None;
        }
        let matched = match kind {
            File => trimmed.eq_ignore_ascii_case(token),
            Suffix => ends_with_ignore_case(trimmed, token),
            Dir => {
                dir_name.eq_ignore_ascii_case(token)
                    && !library_root.is_some_and(|root| root.eq_ignore_ascii_case(dir))
            }
        };
        matched.then_some(t)
    })
}

/// A recognised video file or folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoInfo {
    pub path: String,
    /// The extension without the dot, for files.
    pub container: Option<String>,
    pub name: String,
    pub year: Option<i32>,
    pub extra_type: Option<ExtraType>,
    pub is_directory: bool,
}

/// Resolve a video file. Returns `None` for non-video files.
#[must_use]
pub fn resolve_file(path: &str, library_root: Option<&str>) -> Option<VideoInfo> {
    resolve(path, false, true, library_root)
}

/// [`resolve_file`], optionally leaving the name exactly as on disk.
#[must_use]
pub fn resolve_file_with(
    path: &str,
    parse_name: bool,
    library_root: Option<&str>,
) -> Option<VideoInfo> {
    resolve(path, false, parse_name, library_root)
}

/// Resolve a folder holding a video (a movie folder, a DVD/Blu-ray rip).
#[must_use]
pub fn resolve_directory(
    path: &str,
    parse_name: bool,
    library_root: Option<&str>,
) -> Option<VideoInfo> {
    resolve(path, true, parse_name, library_root)
}

fn resolve(
    path: &str,
    is_directory: bool,
    parse_name: bool,
    library_root: Option<&str>,
) -> Option<VideoInfo> {
    if path.is_empty() {
        return None;
    }
    let container = if is_directory {
        None
    } else {
        // Stub files (`.disc`) are not supported; they were a placeholder
        // for physical media upstream.
        let ext =
            extensions::extension(path).filter(|e| extensions::VIDEO.contains(&e.as_str()))?;
        Some(ext.trim_start_matches('.').to_owned())
    };

    let file_name = crate::file_name(path);
    let mut name = if is_directory {
        file_name
    } else {
        stem(file_name)
    }
    .to_owned();
    let mut year = None;
    if parse_name {
        let c = clean::clean_date_time(&name);
        name = c.name;
        year = c.year;
        if let Some(cleaned) = clean::clean_string(&name) {
            name = cleaned;
        }
    }

    Some(VideoInfo {
        path: path.to_owned(),
        container,
        name,
        year,
        extra_type: extra_type(path, library_root),
        is_directory,
    })
}

/// Read a provider id embedded in a name, e.g. `[tmdbid-603]` or
/// `[imdbid=tt0133093]`. For `imdbid`, a bare `tt1234567` also counts.
#[must_use]
pub fn attribute_value(s: &str, attribute: &str) -> Option<String> {
    if s.is_empty() || attribute.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    let attr = attribute.to_ascii_lowercase();
    let bytes = s.as_bytes();
    let mut offset = 0;
    while let Some(rel) = lower[offset..].find(&attr) {
        let start = offset + rel;
        let end = start + attr.len();
        // Upstream needs room for "=", one character and "]" after the
        // attribute, measured from the current search window.
        if start - offset >= (s.len() - offset).saturating_sub(attr.len() + 2) {
            break;
        }
        if start > offset
            && bytes[start - 1] == b'['
            && matches!(bytes.get(end), Some(b'=' | b'-'))
            && let Some(close) = s[end..].find(']')
            && close > 1
        {
            return Some(s[end + 1..end + close].trim().to_owned());
        }
        offset = end;
    }
    if attr == "imdbid" {
        return find_imdb_id(&s[offset..]);
    }
    None
}

/// The first `tt` followed by seven or eight digits.
fn find_imdb_id(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut i = 0;
    while b.len() - i >= 9 {
        let pos = text[i..].find("tt")? + i;
        let digits = b[pos + 2..]
            .iter()
            .take(8)
            .take_while(|c| c.is_ascii_digit())
            .count();
        if digits >= 7 {
            return Some(text[pos..pos + 2 + digits].to_owned());
        }
        i = pos + 2 + digits;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radarr_style_movie() {
        let v = resolve_file(
            "/mnt/speedy/plex/movies/The Matrix (1999)/The Matrix (1999) Bluray-1080p.mkv",
            None,
        )
        .unwrap();
        assert_eq!(v.name, "The Matrix");
        assert_eq!(v.year, Some(1999));
        assert_eq!(v.container.as_deref(), Some("mkv"));
        assert_eq!(v.extra_type, None);
    }

    #[test]
    fn extras_by_folder_and_suffix() {
        assert_eq!(
            extra_type("/m/Movie (2000)/trailers/Teaser.mkv", None),
            Some(ExtraType::Trailer)
        );
        assert_eq!(
            extra_type("/m/Movie (2000)/Movie-trailer2.mp4", None),
            Some(ExtraType::Trailer)
        );
        assert_eq!(
            extra_type("/m/Movie (2000)/Featurettes/x.mkv", None),
            Some(ExtraType::Featurette)
        );
        assert_eq!(extra_type("/m/Movie (2000)/Movie.mkv", None), None);
        assert_eq!(
            extra_type("/m/extras/Movie.mkv", Some("/m/extras")),
            None,
            "library root named extras"
        );
        assert_eq!(
            extra_type("/m/Movie/theme.mp3", None),
            Some(ExtraType::ThemeSong)
        );
        assert_eq!(
            extra_folder("Behind The Scenes"),
            Some(ExtraType::BehindTheScenes)
        );
    }

    #[test]
    fn non_video_is_rejected() {
        assert!(resolve_file("/m/Movie/movie.nfo", None).is_none());
    }

    // Upstream PathExtensionsTests.GetAttributeValue_ValidArgs_Correct.
    #[test]
    fn attribute_values() {
        let cases: &[(&str, &str, Option<&str>)] = &[
            (
                "Superman: Red Son [imdbid=tt10985510]",
                "imdbid",
                Some("tt10985510"),
            ),
            (
                "Superman: Red Son [imdbid-tt10985510]",
                "imdbid",
                Some("tt10985510"),
            ),
            (
                "Superman: Red Son - tt10985510",
                "imdbid",
                Some("tt10985510"),
            ),
            ("Superman: Red Son", "imdbid", None),
            ("Superman: Red Son", "something", None),
            (
                "Superman: Red Son [imdbid1=tt11111111][imdbid=tt10985510]",
                "imdbid",
                Some("tt10985510"),
            ),
            (
                "Superman: Red Son [imdbid1-tt11111111][imdbid=tt10985510]",
                "imdbid",
                Some("tt10985510"),
            ),
            (
                "Superman: Red Son [tmdbid=618355][imdbid=tt10985510]",
                "imdbid",
                Some("tt10985510"),
            ),
            (
                "Superman: Red Son [tmdbid-618355][imdbid-tt10985510]",
                "imdbid",
                Some("tt10985510"),
            ),
            (
                "Superman: Red Son [tmdbid-618355][imdbid-tt10985510]",
                "tmdbid",
                Some("618355"),
            ),
            (
                "Superman: Red Son [providera-id=1]",
                "providera-id",
                Some("1"),
            ),
            (
                "Superman: Red Son [providerb-id=2]",
                "providerb-id",
                Some("2"),
            ),
            (
                "Superman: Red Son [providera id=4]",
                "providera id",
                Some("4"),
            ),
            (
                "Superman: Red Son [providerb id=5]",
                "providerb id",
                Some("5"),
            ),
            ("Superman: Red Son [tmdbid=3]", "tmdbid", Some("3")),
            ("Superman: Red Son [tvdbid-6]", "tvdbid", Some("6")),
            ("[tmdbid=618355]", "tmdbid", Some("618355")),
            ("[tmdbid-618355]", "tmdbid", Some("618355")),
            ("tmdbid=111111][tmdbid=618355]", "tmdbid", Some("618355")),
            ("[tmdbid=618355]tmdbid=111111]", "tmdbid", Some("618355")),
            ("tmdbid=618355]", "tmdbid", None),
            ("[tmdbid=618355", "tmdbid", None),
            ("tmdbid=618355", "tmdbid", None),
            ("tmdbid=", "tmdbid", None),
            ("tmdbid", "tmdbid", None),
            ("[tmdbid=][imdbid=tt10985510]", "tmdbid", None),
            ("[tmdbid-][imdbid-tt10985510]", "tmdbid", None),
            (
                "Superman: Red Son [tmdbid-618355][tmdbid=1234567]",
                "tmdbid",
                Some("618355"),
            ),
        ];
        let mut failed = vec![];
        for (s, a, want) in cases {
            let got = attribute_value(s, a);
            if got.as_deref() != *want {
                failed.push(format!("{s:?} {a}: got {got:?}, want {want:?}"));
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }
}
