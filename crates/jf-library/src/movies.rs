//! Movie libraries. Follows upstream's `MovieResolver`: a folder holding one
//! movie (with its versions, parts and extras) becomes that movie; a folder
//! holding several becomes a plain folder of movies; DVD and Blu-ray folders
//! are one movie each.

use std::path::Path;

use jf_core::id::JfId;
use jf_core::item::{ItemKind, ScannedItem};
use jf_naming::video_list::{self, ListKind, VideoGroup};
use jf_naming::{clean, video};

use crate::common::{
    ExtraCandidate, disc_type, file_facts, find_extras, push_extras, push_video_group, videos_in,
};
use crate::{Library, fs, item_id};

pub(crate) fn scan_root(lib: &Library, root: &str, out: &mut Vec<ScannedItem>) {
    scan_dir(lib, root, root, lib.id, true, out);
}

fn scan_dir(
    lib: &Library,
    root: &str,
    dir: &str,
    parent_id: JfId,
    is_root: bool,
    out: &mut Vec<ScannedItem>,
) {
    let entries = fs::list(Path::new(dir));

    if !is_root && let Some(vt) = disc_type(&entries) {
        let info = video::resolve_directory(dir, true, Some(root));
        let (name, year) = info.map_or_else(
            || (crate::fs_name(dir).to_owned(), None),
            |i| (i.name, i.year),
        );
        let (_, modified) = file_facts(dir);
        let id = item_id(ItemKind::Movie, dir);
        out.push(ScannedItem {
            parent_id: Some(parent_id),
            path: Some(dir.to_owned()),
            video_type: Some(vt),
            production_year: year,
            file_modified_at: modified,
            ..ScannedItem::new(id, ItemKind::Movie, lib.id, name)
        });
        let extras = find_extras(&entries, dir);
        push_extras(lib, id, &extras, out);
        return;
    }

    let videos = videos_in(&entries, dir, true);
    let groups = video_list::resolve(videos, !is_root, true, Some(dir), ListKind::Movies);
    let (movies, _extras): (Vec<&VideoGroup>, Vec<&VideoGroup>) =
        groups.iter().partition(|g| g.extra_type.is_none());

    if !is_root && movies.len() == 1 {
        // A movie folder: the folder is the movie, extras belong to it, and
        // nothing below it is scanned for more movies.
        let g = movies[0];
        let (name, year) = movie_name(g);
        let id = push_video_group(
            lib,
            ItemKind::Movie,
            g,
            &name,
            Some(parent_id),
            &|_, _| {},
            out,
        );
        if let Some(item) = out.iter_mut().find(|i| i.id == id) {
            item.production_year = item.production_year.or(year);
        }
        let extras = find_extras(&entries, dir);
        push_extras(lib, id, &extras, out);
        return;
    }

    // A folder of several movies (or the library root).
    let folder_id = if is_root {
        parent_id
    } else {
        let id = item_id(ItemKind::Folder, dir);
        let (_, modified) = file_facts(dir);
        out.push(ScannedItem {
            parent_id: Some(parent_id),
            path: Some(dir.to_owned()),
            file_modified_at: modified,
            ..ScannedItem::new(id, ItemKind::Folder, lib.id, crate::fs_name(dir))
        });
        id
    };

    let extras = find_extras(&entries, dir);
    let mut owned: Vec<(JfId, String)> = Vec::new();
    for g in &movies {
        let (name, _) = movie_name(g);
        let id = push_video_group(
            lib,
            ItemKind::Movie,
            g,
            &name,
            Some(folder_id),
            &|_, _| {},
            out,
        );
        for item in out.iter_mut().filter(|i| {
            i.id == id || (i.primary_version_id == Some(id) && i.kind == ItemKind::Movie)
        }) {
            item.in_mixed_folder = true;
        }
        owned.push((id, g.name.clone()));
    }
    // In a shared folder, an extra belongs to the movie whose name it
    // carries (`Movie-trailer.mkv`); others can't be placed.
    for (id, name) in &owned {
        let mine: Vec<ExtraCandidate> = extras
            .iter()
            .filter(|c| c.named_after_owner && extra_owner_name(&c.path).eq_ignore_ascii_case(name))
            .map(|c| ExtraCandidate {
                path: c.path.clone(),
                extra_type: c.extra_type,
                own_name: c.own_name.clone(),
                named_after_owner: c.named_after_owner,
                container: c.container.clone(),
            })
            .collect();
        push_extras(lib, *id, &mine, out);
    }

    for e in entries.iter().filter(|e| e.is_dir) {
        if video::extra_folder(&e.name).is_some() {
            continue;
        }
        scan_dir(lib, root, &e.path, folder_id, false, out);
    }
}

/// Display name and year for a movie group, cleaned of release tags.
fn movie_name(g: &VideoGroup) -> (String, Option<i32>) {
    let c = clean::clean_date_time(&g.name);
    let name = clean::clean_string(&c.name).unwrap_or(c.name);
    (name, c.year.or(g.year))
}

/// The owner name an extra file carries: `Movie (2000)-trailer.mkv` gives
/// `Movie`.
fn extra_owner_name(path: &str) -> String {
    let stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let base = stem
        .rsplit_once(['-', '.', '_'])
        .map_or(stem, |(b, _)| b)
        .trim()
        .trim_end_matches(['-', ' ']);
    video::resolve_file_with(&format!("{base}.mkv"), true, None)
        .map_or_else(String::new, |i| i.name)
}
