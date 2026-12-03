//! Music libraries: folders into artists, albums and tracks, the way
//! upstream's `MusicArtistResolver`, `MusicAlbumResolver` and
//! `AudioResolver` do it, so every item keeps the id (and history) it has
//! in Jellyfin today.
//!
//! Only the folder structure is decided here. Tags (titles, artists, track
//! numbers) are read afterwards, and only for new or changed files.
//!
//! Every directory is listed once: the look-ahead that decides whether a
//! folder is an artist or an album keeps its listings for the walk that
//! follows, which matters on spinning disks with 20,000 album folders.

use std::collections::HashMap;
use std::path::Path;

use jf_core::id::JfId;
use jf_core::item::{ItemKind, ScannedItem};
use jf_naming::audio;

use crate::fs::{self, Entry};
use crate::{Library, fs_name, item_id};

/// Directory listings, each read at most once per scan.
#[derive(Default)]
struct Lister {
    cache: HashMap<String, Vec<Entry>>,
}

impl Lister {
    fn get(&mut self, dir: &str) -> &[Entry] {
        self.cache
            .entry(dir.to_owned())
            .or_insert_with(|| fs::list(Path::new(dir)))
    }

    /// The listing, which is no longer needed after this.
    fn take(&mut self, dir: &str) -> Vec<Entry> {
        self.cache
            .remove(dir)
            .unwrap_or_else(|| fs::list(Path::new(dir)))
    }

    fn subdirs(&mut self, dir: &str) -> Vec<String> {
        self.get(dir)
            .iter()
            .filter(|e| e.is_dir)
            .map(|e| e.path.clone())
            .collect()
    }

    fn has_track(&mut self, dir: &str) -> bool {
        self.get(dir)
            .iter()
            .any(|e| !e.is_dir && audio::is_track(&e.path))
    }

    /// Upstream's `ContainsMusic`: tracks directly inside, or (with
    /// `allow_subfolders`) only disc folders (`CD1`, `Disc 2`) with tracks.
    fn contains_music(&mut self, dir: &str, allow_subfolders: bool) -> bool {
        if self.has_track(dir) {
            return true;
        }
        if !allow_subfolders {
            return false;
        }
        let mut discs = 0;
        for sub in self.subdirs(dir) {
            if self.contains_music(&sub, false) {
                if audio::is_multi_part(&sub) {
                    discs += 1;
                } else {
                    // Music in a folder that isn't a disc: not one album.
                    return false;
                }
            }
        }
        discs > 0
    }

    /// Upstream's `MusicAlbumResolver.IsMusicAlbum`.
    ///
    /// Upstream also means to reject folders inside an artist's `Singles`
    /// or `Live` folder, but compares the whole parent path with the bare
    /// folder name, so the check never matches. It is left out here too so
    /// albums keep their kind (and id).
    fn is_album(&mut self, dir: &str) -> bool {
        self.contains_music(dir, true)
    }

    /// Upstream's `MusicArtistResolver`: an `artist.nfo`, a release-type
    /// subfolder (`Albums`, `Singles`), or a subfolder that is an album.
    fn is_artist(&mut self, dir: &str) -> bool {
        if self
            .get(dir)
            .iter()
            .any(|e| !e.is_dir && e.name.eq_ignore_ascii_case("artist.nfo"))
        {
            return true;
        }
        for sub in self.subdirs(dir) {
            if audio::is_artist_subfolder(fs_name(&sub)) {
                return true;
            }
            if audio::is_multi_part(&sub) {
                continue;
            }
            if self.is_album(&sub) {
                return true;
            }
        }
        false
    }
}

/// Where in the tree a folder sits.
#[derive(Clone, Copy)]
struct Ctx {
    /// Below an artist folder: no nested artists.
    in_artist: bool,
    /// Below an album folder: everything else is a plain folder.
    album: Option<JfId>,
}

pub(crate) fn scan_root(lib: &Library, root: &str, out: &mut Vec<ScannedItem>) {
    let mut lister = Lister::default();
    walk(
        lib,
        &mut lister,
        root,
        lib.id,
        Ctx {
            in_artist: false,
            album: None,
        },
        out,
    );
}

fn walk(
    lib: &Library,
    lister: &mut Lister,
    dir: &str,
    parent_id: JfId,
    ctx: Ctx,
    out: &mut Vec<ScannedItem>,
) {
    for e in lister.take(dir) {
        if e.is_dir {
            let (kind, child_ctx) = if ctx.album.is_some() {
                (ItemKind::Folder, ctx)
            } else if !ctx.in_artist && lister.is_artist(&e.path) {
                (
                    ItemKind::MusicArtist,
                    Ctx {
                        in_artist: true,
                        album: None,
                    },
                )
            } else if lister.is_album(&e.path) {
                (ItemKind::MusicAlbum, ctx)
            } else {
                (ItemKind::Folder, ctx)
            };
            let id = item_id(kind, &e.path);
            let child_ctx = if kind == ItemKind::MusicAlbum {
                Ctx {
                    album: Some(id),
                    ..child_ctx
                }
            } else {
                child_ctx
            };
            out.push(ScannedItem {
                parent_id: Some(parent_id),
                path: Some(e.path.clone()),
                file_modified_at: e.modified,
                ..ScannedItem::new(id, kind, lib.id, e.name.clone())
            });
            walk(lib, lister, &e.path, id, child_ctx, out);
        } else if audio::is_track(&e.path) {
            let stem = Path::new(&e.name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(&e.name)
                .to_owned();
            out.push(ScannedItem {
                parent_id: Some(parent_id),
                album_id: ctx.album,
                path: Some(e.path.clone()),
                container: jf_naming::extensions::extension(&e.path)
                    .map(|x| x.trim_start_matches('.').to_owned()),
                size: Some(e.size),
                file_modified_at: e.modified,
                ..ScannedItem::new(
                    item_id(ItemKind::Audio, &e.path),
                    ItemKind::Audio,
                    lib.id,
                    stem,
                )
            });
        }
    }
}
