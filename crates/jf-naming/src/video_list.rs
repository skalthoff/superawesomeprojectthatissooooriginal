//! Grouping a folder's video files into videos: stacked parts, alternate
//! versions (`Movie - 1080p.mkv`, `Movie - 4K.mkv`) and extras. Ported from
//! `VideoListResolver`.

use std::sync::LazyLock;

use fancy_regex::Regex;

use crate::episode::{self, Filter};
use crate::video::{self, ExtraType, VideoInfo};
use crate::{clean, collate, re, stack};

/// One video: its file(s), and any alternate versions of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoGroup {
    pub name: String,
    pub year: Option<i32>,
    /// More than one file for a stacked (multi-part) video.
    pub files: Vec<VideoInfo>,
    pub alternate_versions: Vec<VideoGroup>,
    pub extra_type: Option<ExtraType>,
}

/// Library kind, as far as grouping cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    Movies,
    TvShows,
    Other,
}

static RESOLUTION: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)[0-9]{2}[0-9]+[ip]"));
static MULTI_VERSION: LazyLock<Regex> = LazyLock::new(|| re(r"^\[([^\]]*)\]"));

/// Group `videos` (already resolved with [`video::resolve_file`] or
/// [`video::resolve_directory`]).
#[must_use]
pub fn resolve(
    videos: Vec<VideoInfo>,
    support_multi_version: bool,
    parse_name: bool,
    library_root: Option<&str>,
    kind: ListKind,
) -> Vec<VideoGroup> {
    // Extras are left out of stacking, or they could break a stack.
    let non_extras: Vec<(&str, bool)> = videos
        .iter()
        .filter(|v| v.extra_type.is_none())
        .map(|v| (v.path.as_str(), v.is_directory))
        .collect();
    let stacks = stack::resolve(&non_extras);

    let mut remaining = Vec::new();
    let mut standalone = Vec::new();
    for v in videos {
        if stacks
            .iter()
            .any(|s| s.contains_file(&v.path, v.is_directory))
        {
            continue;
        }
        if v.extra_type.is_none() {
            standalone.push(v);
        } else {
            remaining.push(v);
        }
    }

    let mut list = Vec::new();
    for s in stacks {
        let files: Vec<VideoInfo> = s
            .files
            .iter()
            .filter_map(|f| {
                if s.is_directory {
                    video::resolve_directory(f, parse_name, library_root)
                } else {
                    video::resolve_file_with(f, parse_name, library_root)
                }
            })
            .collect();
        if files.is_empty() {
            continue;
        }
        list.push(VideoGroup {
            name: s.name,
            year: files[0].year,
            files,
            alternate_versions: Vec::new(),
            extra_type: None,
        });
    }
    for m in standalone {
        list.push(VideoGroup {
            name: m.name.clone(),
            year: m.year,
            files: vec![m],
            alternate_versions: Vec::new(),
            extra_type: None,
        });
    }

    if support_multi_version {
        list = if kind == ListKind::TvShows {
            episodes_grouped_by_version(list)
        } else {
            videos_grouped_by_version(list)
        };
    }

    list.extend(remaining.into_iter().map(|v| VideoGroup {
        name: v.name.clone(),
        year: v.year,
        extra_type: v.extra_type,
        files: vec![v],
        alternate_versions: Vec::new(),
    }));
    list
}

/// The file name without extension, or the whole name for a folder.
fn base_name(v: &VideoInfo) -> &str {
    let name = crate::file_name(&v.path);
    if v.is_directory {
        return name;
    }
    match name.rfind('.') {
        Some(i) => &name[..i],
        None => name,
    }
}

fn parent_folder_name(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => crate::file_name(&path[..i]),
        None => "",
    }
}

fn videos_grouped_by_version(videos: Vec<VideoGroup>) -> Vec<VideoGroup> {
    let Some(first) = videos.first() else {
        return videos;
    };
    let folder_name = parent_folder_name(&first.files[0].path).to_owned();
    if folder_name.chars().count() <= 1 || !have_same_year(&videos) {
        return videos;
    }

    let mut primary = None;
    for (i, v) in videos.iter().enumerate() {
        if v.extra_type.is_some() {
            continue;
        }
        let base = base_name(&v.files[0]);
        if !eligible_for_multi_version(&folder_name, base) {
            return videos;
        }
        if folder_name == base {
            primary = Some(i);
        }
    }
    vec![organize_alternate_versions(
        videos,
        primary,
        Some(folder_name),
    )]
}

fn have_same_year(videos: &[VideoGroup]) -> bool {
    let first = videos[0].year;
    videos.iter().all(|v| v.year == first)
}

fn eligible_for_multi_version(folder_name: &str, file_name: &str) -> bool {
    let Some(prefix) = file_name.get(..folder_name.len()) else {
        return false;
    };
    if prefix.to_lowercase() != folder_name.to_lowercase() {
        return false;
    }
    let mut rest = file_name[folder_name.len()..].trim().to_owned();
    if let Some(cleaned) = clean::clean_string(&rest) {
        rest = cleaned.trim().to_owned();
    }
    rest.is_empty()
        || rest.starts_with(['-', '_', '.'])
        || MULTI_VERSION.is_match(&rest).unwrap_or(false)
}

fn episodes_grouped_by_version(videos: Vec<VideoGroup>) -> Vec<VideoGroup> {
    if videos.len() < 2 {
        return videos;
    }
    let mut result = Vec::new();
    // Keyed case-insensitively; insertion order kept.
    let mut groups: Vec<(String, Vec<VideoGroup>)> = Vec::new();
    for v in videos {
        match episode_version_key(&v.files[0].path) {
            None => result.push(v),
            Some(key) => match groups
                .iter_mut()
                .find(|(k, _)| k.eq_ignore_ascii_case(&key))
            {
                Some((_, g)) => g.push(v),
                None => groups.push((key, vec![v])),
            },
        }
    }
    for (_, mut group) in groups {
        if group.len() == 1 {
            result.push(group.remove(0));
        } else {
            result.push(organize_alternate_versions(group, None, None));
        }
    }
    result
}

fn episode_version_key(path: &str) -> Option<String> {
    // Optimistic rules are guesses; merging on a guess would hide episodes.
    let filter = Filter {
        is_optimistic: Some(false),
        ..Filter::default()
    };
    // Extended parsing reads multi-episode ranges, which the key needs.
    let e = episode::parse_with(path, false, filter, true)?;
    if e.is_by_date {
        return match (e.year, e.month, e.day) {
            (Some(y), Some(m), Some(d)) => Some(format!("D{y}{m:02}{d:02}")),
            _ => None,
        };
    }
    // Upstream keys on season and episode only, which merges `S01E01` with
    // a double episode `S01E01-E02`; the ending keeps them apart.
    match (e.season_number, e.episode_number, e.ending_episode_number) {
        (Some(s), Some(ep), Some(end)) => Some(format!("S{s}E{ep}-E{end}")),
        (Some(s), Some(ep), None) => Some(format!("S{s}E{ep}")),
        _ => None,
    }
}

/// The order upstream lists a video's versions in (after the primary):
/// files with a resolution in their names first, highest first, then the
/// rest by name.
#[must_use]
pub fn version_order(a_path: &str, b_path: &str) -> std::cmp::Ordering {
    let stem = |p: &str| {
        let name = crate::file_name(p);
        name.rfind('.').map_or(name, |i| &name[..i]).to_owned()
    };
    stem_order(&stem(a_path), &stem(b_path))
}

fn stem_order(a: &str, b: &str) -> std::cmp::Ordering {
    let res_of = |s: &str| {
        RESOLUTION
            .find(s)
            .ok()
            .flatten()
            .map(|m| m.as_str().to_owned())
    };
    match (res_of(a), res_of(b)) {
        (Some(ra), Some(rb)) => {
            collate::compare_numeric(&rb, &ra).then_with(|| collate::compare_numeric(a, b))
        }
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => collate::compare_numeric(a, b),
    }
}

fn organize_alternate_versions(
    mut videos: Vec<VideoGroup>,
    primary_override: Option<usize>,
    name_override: Option<String>,
) -> VideoGroup {
    // Remember the override by identity before reordering.
    let override_path = primary_override.map(|i| videos[i].files[0].path.clone());

    if videos.len() > 1 {
        videos.sort_by(|a, b| stem_order(base_name(&a.files[0]), base_name(&b.files[0])));
    }

    let idx = override_path
        .and_then(|p| videos.iter().position(|v| v.files[0].path == p))
        .or_else(|| videos.iter().position(|v| v.files.len() > 1))
        .unwrap_or(0);
    let mut primary = videos.remove(idx);
    primary.alternate_versions = videos;
    if let Some(n) = name_override {
        primary.name = n;
    }
    primary
}
