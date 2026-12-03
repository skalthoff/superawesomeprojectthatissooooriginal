//! Pieces shared by the movie and TV scanners.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use jf_core::item::{ItemKind, ScannedItem, VideoType};
use jf_naming::extensions;
use jf_naming::video::{self, ExtraType, VideoInfo};
use jf_naming::video_list::VideoGroup;

use crate::fs::{self, Entry};
use crate::{Library, extra_type_key, extra_type_name, item_id};

/// Size and modification time of a file.
pub(crate) fn file_facts(path: &str) -> (Option<u64>, Option<DateTime<Utc>>) {
    match std::fs::metadata(path) {
        Ok(m) => (Some(m.len()), m.modified().ok().map(DateTime::<Utc>::from)),
        Err(_) => (None, None),
    }
}

/// A video item for one file group: the primary file (with any stacked
/// parts) plus one item per alternate version. Returns the primary's id.
pub(crate) fn push_video_group(
    lib: &Library,
    kind: ItemKind,
    group: &VideoGroup,
    name: &str,
    parent_id: Option<JfId>,
    fill: &dyn Fn(&mut ScannedItem, &VideoInfo),
    out: &mut Vec<ScannedItem>,
) -> JfId {
    let primary = push_video(
        lib,
        kind,
        &group.files,
        name,
        group.year,
        parent_id,
        fill,
        out,
    );
    for alt in &group.alternate_versions {
        let alt_id = push_video(
            lib,
            kind,
            &alt.files,
            name,
            alt.year.or(group.year),
            parent_id,
            fill,
            out,
        );
        if let Some(item) = out.iter_mut().rev().find(|i| i.id == alt_id) {
            item.primary_version_id = Some(primary);
        }
    }
    primary
}

#[allow(clippy::too_many_arguments)]
fn push_video(
    lib: &Library,
    kind: ItemKind,
    files: &[VideoInfo],
    name: &str,
    year: Option<i32>,
    parent_id: Option<JfId>,
    fill: &dyn Fn(&mut ScannedItem, &VideoInfo),
    out: &mut Vec<ScannedItem>,
) -> JfId {
    let first = &files[0];
    let id = item_id(kind, &first.path);
    let (size, modified) = file_facts(&first.path);
    let mut item = ScannedItem {
        parent_id,
        path: Some(first.path.clone()),
        video_type: Some(VideoType::VideoFile),
        additional_parts: files[1..].iter().map(|f| f.path.clone()).collect(),
        production_year: year,
        container: first.container.clone(),
        size,
        file_modified_at: modified,
        ..ScannedItem::new(id, kind, lib.id, name)
    };
    fill(&mut item, first);
    out.push(item);
    id
}

/// DVD or Blu-ray folder structure inside a folder, if any.
pub(crate) fn disc_type(entries: &[Entry]) -> Option<VideoType> {
    entries.iter().find_map(|e| {
        let n = e.name.to_ascii_lowercase();
        if e.is_dir && n == "bdmv" {
            Some(VideoType::BluRay)
        } else if (e.is_dir && n == "video_ts") || (!e.is_dir && n == "video_ts.ifo") {
            Some(VideoType::Dvd)
        } else {
            None
        }
    })
}

/// A candidate extra found next to (or in a folder below) its owner.
pub(crate) struct ExtraCandidate {
    pub path: String,
    pub extra_type: ExtraType,
    /// The extra's own name from its file name.
    pub own_name: String,
    /// Named after its owner (`trailer.mkv`, `Movie-trailer.mkv`), so it
    /// gets a generated name like `Trailer 2`.
    pub named_after_owner: bool,
    pub container: Option<String>,
}

/// Extras in folder `dir`'s listing: suffix/file-name extras among its
/// files, and everything in extras subfolders (`trailers/`, `extras/`, ...).
/// As in [`videos_in`], `dir`'s own name never makes its files extras.
pub(crate) fn find_extras(entries: &[Entry], dir: &str) -> Vec<ExtraCandidate> {
    let mut out = Vec::new();
    for e in entries {
        if e.is_dir {
            let Some(folder_type) = video::extra_folder(&e.name) else {
                continue;
            };
            for f in fs::list(std::path::Path::new(&e.path)) {
                if f.is_dir {
                    continue;
                }
                // The folder decides the type; a file-level rule may refine
                // an "extras" folder's Unknown.
                let file_type = video::extra_type(&f.path, Some(dir));
                let t = match (folder_type, file_type) {
                    (ExtraType::Unknown, Some(t)) => t,
                    _ => folder_type,
                };
                if let Some(c) = candidate(&f.path, t, false) {
                    out.push(c);
                }
            }
        } else if let Some(t) = video::extra_type(&e.path, Some(dir))
            && let Some(c) = candidate(&e.path, t, true)
        {
            out.push(c);
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn candidate(path: &str, t: ExtraType, beside_owner: bool) -> Option<ExtraCandidate> {
    let is_audio = t == ExtraType::ThemeSong;
    if is_audio && !extensions::is_audio(path) || !is_audio && !extensions::is_video(path) {
        return None;
    }
    let info = video::resolve_file_with(path, false, None);
    let stem = std::path::Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_owned();
    Some(ExtraCandidate {
        path: path.to_owned(),
        extra_type: t,
        own_name: stem,
        named_after_owner: beside_owner,
        container: info
            .and_then(|i| i.container)
            .or_else(|| extensions::extension(path).map(|e| e.trim_start_matches('.').to_owned())),
    })
}

/// Turn extra candidates into items owned by `owner`.
pub(crate) fn push_extras(
    lib: &Library,
    owner: JfId,
    extras: &[ExtraCandidate],
    out: &mut Vec<ScannedItem>,
) {
    let mut counters: HashMap<ExtraType, u32> = HashMap::new();
    for c in extras {
        let kind = match c.extra_type {
            ExtraType::Trailer => ItemKind::Trailer,
            ExtraType::ThemeSong => ItemKind::Audio,
            _ => ItemKind::Video,
        };
        let name = if c.named_after_owner {
            let seen = counters.entry(c.extra_type).or_insert(0);
            *seen += 1;
            let base = extra_type_name(c.extra_type);
            if *seen == 1 {
                base.to_owned()
            } else {
                format!("{base} {seen}")
            }
        } else {
            c.own_name.clone()
        };
        let (size, modified) = file_facts(&c.path);
        out.push(ScannedItem {
            owner_id: Some(owner),
            extra_type: Some(extra_type_key(c.extra_type)),
            path: Some(c.path.clone()),
            video_type: (kind != ItemKind::Audio).then_some(VideoType::VideoFile),
            container: c.container.clone(),
            size,
            file_modified_at: modified,
            ..ScannedItem::new(item_id(kind, &c.path), kind, lib.id, name)
        });
    }
}

/// Resolve the video files directly in folder `dir` (extras included).
///
/// The folder's own name never makes its videos extras: a show or movie
/// folder called `Extras` or `Shorts` holds the real thing. Extras folders
/// are found separately, as subfolders, by [`find_extras`].
pub(crate) fn videos_in(entries: &[Entry], dir: &str, parse_name: bool) -> Vec<VideoInfo> {
    entries
        .iter()
        .filter(|e| !e.is_dir && extensions::is_video(&e.path))
        .filter_map(|e| video::resolve_file_with(&e.path, parse_name, Some(dir)))
        .collect()
}
