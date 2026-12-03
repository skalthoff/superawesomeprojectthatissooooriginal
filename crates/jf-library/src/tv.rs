//! TV libraries. Follows upstream's `SeriesResolver`, `SeasonResolver`,
//! `EpisodeResolver` and the season handling in `SeriesMetadataService`:
//! each top-level folder is a series, its subfolders are seasons, and
//! episodes outside a season folder get a virtual season from their number.

use std::collections::BTreeSet;
use std::path::Path;

use chrono::NaiveDate;
use jf_core::id::JfId;
use jf_core::item::{ItemKind, ScannedItem};
use jf_naming::video_list::{self, ListKind};
use jf_naming::{episode, season, series, video};

use crate::common::{file_facts, find_extras, push_extras, push_video_group, videos_in};
use crate::{Library, fs, item_id};

pub(crate) fn scan_root(lib: &Library, root: &str, out: &mut Vec<ScannedItem>) {
    for e in fs::list(Path::new(root)) {
        if e.is_dir {
            scan_series(lib, root, &e.path, out);
        }
    }
}

/// Episodes found under a series, before seasons are assigned.
struct Found {
    /// Index into `out` of the primary item and its alternates.
    items: Vec<usize>,
    /// The season folder it was found in, if any.
    folder_season: Option<(JfId, Option<i32>)>,
}

fn scan_series(lib: &Library, root: &str, dir: &str, out: &mut Vec<ScannedItem>) {
    let info = series::resolve(dir);
    let series_id = item_id(ItemKind::Series, dir);
    let (_, modified) = file_facts(dir);
    out.push(ScannedItem {
        parent_id: Some(lib.id),
        path: Some(dir.to_owned()),
        production_year: info.year,
        file_modified_at: modified,
        ..ScannedItem::new(series_id, ItemKind::Series, lib.id, &info.name)
    });

    let entries = fs::list(Path::new(dir));
    let extras = find_extras(&entries, dir);
    push_extras(lib, series_id, &extras, out);

    let mut found: Vec<Found> = Vec::new();
    // Physical seasons: (id, number).
    let mut seasons: Vec<(JfId, Option<i32>)> = Vec::new();

    collect_episodes(lib, root, dir, &entries, series_id, None, &mut found, out);

    for e in entries.iter().filter(|e| e.is_dir) {
        if video::extra_folder(&e.name).is_some() {
            continue;
        }
        let parsed = season::parse(&e.path, Some(dir), true, true);
        let number = parsed.as_ref().map(|s| s.number);
        let is_season_folder = parsed.as_ref().is_some_and(|s| s.is_season_folder);
        let sub = fs::list(Path::new(&e.path));
        if number.is_none() || !is_season_folder {
            // A folder named like an episode is not a season.
            let test = format!("/test/{}", e.name);
            if episode::parse(&test, true)
                .is_some_and(|p| p.episode_number.is_some() && p.season_number.is_some())
            {
                collect_tree(lib, root, &e.path, &sub, series_id, None, &mut found, out);
                continue;
            }
            if !has_any_video(&e.path) {
                continue;
            }
        }
        let season_id = item_id(ItemKind::Season, &e.path);
        let name = match number {
            Some(0) => "Specials".to_owned(),
            Some(n) => format!("Season {n}"),
            None => e.name.clone(),
        };
        let (_, modified) = file_facts(&e.path);
        out.push(ScannedItem {
            parent_id: Some(series_id),
            series_id: Some(series_id),
            path: Some(e.path.clone()),
            index_number: number,
            file_modified_at: modified,
            ..ScannedItem::new(season_id, ItemKind::Season, lib.id, name)
        });
        seasons.push((season_id, number));
        collect_tree(
            lib,
            root,
            &e.path,
            &sub,
            series_id,
            Some((season_id, number)),
            &mut found,
            out,
        );
    }

    assign_seasons(lib, series_id, &found, &mut seasons, out);
}

/// Episodes in a folder and every non-extras folder below it.
#[allow(clippy::too_many_arguments)]
fn collect_tree(
    lib: &Library,
    root: &str,
    dir: &str,
    entries: &[fs::Entry],
    series_id: JfId,
    folder_season: Option<(JfId, Option<i32>)>,
    found: &mut Vec<Found>,
    out: &mut Vec<ScannedItem>,
) {
    collect_episodes(
        lib,
        root,
        dir,
        entries,
        series_id,
        folder_season,
        found,
        out,
    );
    for e in entries.iter().filter(|e| e.is_dir) {
        if video::extra_folder(&e.name).is_some() {
            continue;
        }
        let sub = fs::list(Path::new(&e.path));
        collect_tree(
            lib,
            root,
            &e.path,
            &sub,
            series_id,
            folder_season,
            found,
            out,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_episodes(
    lib: &Library,
    _root: &str,
    dir: &str,
    entries: &[fs::Entry],
    series_id: JfId,
    folder_season: Option<(JfId, Option<i32>)>,
    found: &mut Vec<Found>,
    out: &mut Vec<ScannedItem>,
) {
    let videos = videos_in(entries, dir, false);
    let groups = video_list::resolve(videos, true, false, Some(dir), ListKind::TvShows);
    for g in groups.iter().filter(|g| g.extra_type.is_none()) {
        let start = out.len();
        let name = Path::new(&g.files[0].path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned();
        push_video_group(
            lib,
            ItemKind::Episode,
            g,
            &name,
            None,
            &|item, file| fill_episode(item, &file.path, series_id),
            out,
        );
        found.push(Found {
            items: (start..out.len()).collect(),
            folder_season,
        });
    }
}

fn fill_episode(item: &mut ScannedItem, path: &str, series_id: JfId) {
    item.series_id = Some(series_id);
    item.production_year = None;
    let Some(p) = episode::parse(path, false) else {
        return;
    };
    if p.is_by_date {
        if let (Some(y), Some(m), Some(d)) = (p.year, p.month, p.day) {
            item.premiere_date = NaiveDate::from_ymd_opt(y, m, d);
        }
        item.production_year = p.year;
    } else {
        item.index_number = p.episode_number;
        item.index_number_end = p.ending_episode_number;
        item.parent_index_number = p.season_number;
    }
}

/// Give every episode a season: its folder's, or one matching its season
/// number (created as a virtual season when no folder exists).
fn assign_seasons(
    lib: &Library,
    series_id: JfId,
    found: &[Found],
    seasons: &mut Vec<(JfId, Option<i32>)>,
    out: &mut Vec<ScannedItem>,
) {
    // Season numbers first: a folder season's number, else season 1 when
    // there is no folder but an episode number or air date.
    for f in found {
        for &i in &f.items {
            let item = &mut out[i];
            if item.parent_index_number.is_none() {
                match f.folder_season {
                    Some((_, n)) => item.parent_index_number = n,
                    None => {
                        if item.index_number.is_some() || item.premiere_date.is_some() {
                            item.parent_index_number = Some(1);
                        }
                    }
                }
            }
        }
    }

    // Virtual seasons for episodes outside season folders.
    let needed: BTreeSet<Option<i32>> = found
        .iter()
        .filter(|f| f.folder_season.is_none())
        .flat_map(|f| {
            f.items
                .iter()
                .map(|&i| out[i].parent_index_number.filter(|n| *n >= 0))
        })
        .collect();
    for number in needed {
        if seasons.iter().any(|(_, n)| *n == number) {
            continue;
        }
        let name = match number {
            None => "Season Unknown".to_owned(),
            Some(0) => "Specials".to_owned(),
            Some(n) => format!("Season {n}"),
        };
        // Upstream: GetNewItemId(series.Id + number + name, typeof(Season)),
        // with the series id in .NET's default (dashed) format.
        let key = format!(
            "{}{}{}",
            series_id.0.hyphenated(),
            number.unwrap_or(-1),
            name
        );
        let id = jf_core::id::JfId::for_item(ItemKind::Season.type_full_name(), &key, false);
        out.push(ScannedItem {
            parent_id: Some(series_id),
            series_id: Some(series_id),
            index_number: number,
            is_virtual: true,
            ..ScannedItem::new(id, ItemKind::Season, lib.id, name)
        });
        seasons.push((id, number));
    }

    for f in found {
        for &i in &f.items {
            let number = out[i].parent_index_number;
            let by_number = seasons
                .iter()
                .find(|(_, n)| *n == number)
                .map(|(id, _)| *id);
            let season = by_number.or(f.folder_season.map(|(id, _)| id));
            out[i].season_id = season;
            out[i].parent_id = season.or(Some(series_id));
        }
    }
}

fn has_any_video(dir: &str) -> bool {
    fs::list(Path::new(dir)).iter().any(|e| {
        if e.is_dir {
            has_any_video(&e.path)
        } else {
            jf_naming::extensions::is_video(&e.path)
        }
    })
}
