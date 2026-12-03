//! Images stored next to media (`poster.jpg`, `fanart.jpg`, `Movie-logo.png`,
//! `season01-poster.jpg`, `Episode-thumb.jpg`, ...). Ported from upstream's
//! `LocalImageProvider` and `EpisodeLocalImageProvider`.

use std::path::Path;

use jf_core::item::ItemKind;

/// Image extensions in upstream's order of preference.
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "tbn", "gif", "svg"];

/// An image found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalImage {
    /// Jellyfin `ImageType`: `Primary`, `Backdrop`, `Logo`, `Thumb`, ...
    pub image_type: &'static str,
    pub path: String,
}

/// The item to find images for.
#[derive(Debug, Clone, Copy)]
pub struct ImageTarget<'a> {
    pub kind: ItemKind,
    /// The item's path; `None` for virtual seasons.
    pub path: Option<&'a str>,
    /// Whether `path` is a folder (series, season, folder, disc movie).
    pub path_is_dir: bool,
    /// A movie sharing its folder with other movies only uses
    /// `<name>-poster.jpg` style names.
    pub in_mixed_folder: bool,
    /// For seasons: the number, name and series folder.
    pub season_number: Option<i32>,
    pub season_name: Option<&'a str>,
    pub series_path: Option<&'a str>,
}

struct File {
    path: String,
    stem: String,
    is_dir: bool,
}

fn list(dir: &Path) -> Vec<File> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(usize, File)> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let path = e.path();
            let meta = std::fs::metadata(&path).ok()?;
            let is_dir = meta.is_dir();
            let rank = if is_dir {
                0
            } else {
                if meta.len() == 0 {
                    return None;
                }
                let ext = path.extension()?.to_str()?.to_ascii_lowercase();
                IMAGE_EXTENSIONS.iter().position(|e| *e == ext)?
            };
            let stem = if is_dir {
                path.file_name()?.to_str()?.to_owned()
            } else {
                path.file_stem()?.to_str()?.to_owned()
            };
            Some((
                rank,
                File {
                    path: path.to_str()?.to_owned(),
                    stem,
                    is_dir,
                },
            ))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.path.cmp(&b.1.path)));
    files.into_iter().map(|(_, f)| f).collect()
}

struct Finder<'a> {
    files: &'a [File],
    out: Vec<LocalImage>,
}

impl Finder<'_> {
    /// Add the first image named `prefix + name` (case-insensitive).
    fn add(&mut self, name: &str, t: &'static str, prefix: &str) -> bool {
        let want = format!("{prefix}{name}").to_lowercase();
        let found = self
            .files
            .iter()
            .find(|f| !f.is_dir && f.stem.to_lowercase() == want);
        match found {
            Some(f) => {
                self.out.push(LocalImage {
                    image_type: t,
                    path: f.path.clone(),
                });
                true
            }
            None => false,
        }
    }

    /// With the item prefix, and (outside mixed folders) without it.
    fn add_both(&mut self, name: &str, t: &'static str, prefix: &str, mixed: bool) -> bool {
        let mut added = self.add(name, t, prefix);
        if !mixed && self.add(name, t, "") {
            added = true;
        }
        added
    }

    fn numbered(&mut self, prefix: &str, first: &str, next: &str, mixed: bool, t: &'static str) {
        let run = |this: &mut Self, p: &str| {
            this.add(&format!("{p}{first}"), t, "");
            let mut missing = 0;
            for i in 1..=20 {
                if !this.add(&format!("{p}{next}{i}"), t, "") {
                    missing += 1;
                    if missing >= 3 {
                        break;
                    }
                }
            }
        };
        run(self, prefix);
        if !mixed {
            run(self, "");
        }
    }
}

fn stem_of(path: &str, is_dir: bool) -> String {
    let p = Path::new(path);
    if is_dir { p.file_name() } else { p.file_stem() }
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_owned()
}

/// Local images for an item, in upstream's order (the first of each type
/// is the one shown).
#[must_use]
pub fn local_images(t: &ImageTarget<'_>) -> Vec<LocalImage> {
    if t.kind == ItemKind::Episode {
        return episode_images(t);
    }
    let mut out = Vec::new();
    if t.kind == ItemKind::Season {
        season_images_from_series(t, &mut out);
    }
    let Some(path) = t.path else {
        return out;
    };
    let folder = if t.path_is_dir {
        Path::new(path).to_path_buf()
    } else {
        Path::new(path)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    };
    let files = list(&folder);
    let stem = stem_of(path, t.path_is_dir);
    let prefix = format!("{stem}-");
    let mixed = t.in_mixed_folder;
    let mut f = Finder { files: &files, out };

    // Primary.
    let names: &[&str] = match t.kind {
        ItemKind::MusicAlbum | ItemKind::MusicArtist => {
            &["folder", "poster", "cover", "jacket", "default", "albumart"]
        }
        ItemKind::Person => &["folder", "poster"],
        ItemKind::Series => &["poster", "folder", "cover", "default", "show"],
        ItemKind::Movie | ItemKind::Video | ItemKind::Trailer => {
            &["poster", "folder", "cover", "default", "movie"]
        }
        _ => &["poster", "folder", "cover", "default"],
    };
    let _ = (!stem.is_empty() && f.add(&stem, "Primary", ""))
        || names.iter().any(|n| f.add(n, "Primary", &prefix))
        || (!mixed && names.iter().any(|n| f.add(n, "Primary", "")));

    let is_video = matches!(
        t.kind,
        ItemKind::Movie | ItemKind::Video | ItemKind::Trailer
    );
    if !f.add_both("logo", "Logo", &prefix, mixed) {
        f.add_both("clearlogo", "Logo", &prefix, mixed);
    }
    f.add_both("clearart", "Art", &prefix, mixed);
    if t.kind == ItemKind::MusicAlbum {
        if !f.add_both("cdart", "Disc", &prefix, mixed) {
            f.add_both("disc", "Disc", &prefix, mixed);
        }
    } else if (is_video || t.kind == ItemKind::BoxSet)
        && !f.add_both("disc", "Disc", &prefix, mixed)
        && !f.add_both("cdart", "Disc", &prefix, mixed)
    {
        f.add_both("discart", "Disc", &prefix, mixed);
    }
    f.add_both("banner", "Banner", &prefix, mixed);
    if !f.add_both("landscape", "Thumb", &prefix, mixed) {
        f.add_both("thumb", "Thumb", &prefix, mixed);
    }

    // Backdrops.
    if !stem.is_empty() {
        f.add(&format!("{stem}-fanart"), "Backdrop", &prefix);
        if !mixed {
            f.add(&format!("{stem}-fanart"), "Backdrop", "");
        }
    }
    f.numbered(&prefix, "fanart", "fanart-", mixed, "Backdrop");
    f.numbered(&prefix, "background", "background-", mixed, "Backdrop");
    f.numbered(&prefix, "art", "art-", mixed, "Backdrop");
    if let Some(dir) = files
        .iter()
        .find(|x| x.is_dir && x.stem.eq_ignore_ascii_case("extrafanart"))
    {
        for img in list(Path::new(&dir.path)).into_iter().filter(|x| !x.is_dir) {
            f.out.push(LocalImage {
                image_type: "Backdrop",
                path: img.path,
            });
        }
    }
    f.numbered(&prefix, "backdrop", "backdrop", mixed, "Backdrop");

    let mut out = f.out;
    // The same file can match twice (with and without the prefix).
    let mut seen = std::collections::HashSet::new();
    out.retain(|i| seen.insert((i.image_type, i.path.clone())));
    out
}

fn season_images_from_series(t: &ImageTarget<'_>, out: &mut Vec<LocalImage>) {
    let (Some(n), Some(series)) = (t.season_number, t.series_path) else {
        return;
    };
    let files = list(Path::new(series));
    let mut f = Finder {
        files: &files,
        out: Vec::new(),
    };
    let by_name = t
        .season_name
        .unwrap_or_default()
        .replace(' ', "")
        .to_lowercase();
    let marker = if n == 0 {
        "-specials".to_owned()
    } else {
        format!("{n:02}")
    };
    let mut prefixes = vec![by_name.clone()];
    if !by_name.eq_ignore_ascii_case(&marker) {
        prefixes.push(format!("season{marker}"));
    }
    for p in prefixes.iter().filter(|p| !p.is_empty()) {
        f.add(&format!("{p}-poster"), "Primary", "");
        f.add(&format!("{p}-fanart"), "Backdrop", "");
        f.add(&format!("{p}-banner"), "Banner", "");
        f.add(&format!("{p}-landscape"), "Thumb", "");
    }
    out.extend(f.out);
}

fn episode_images(t: &ImageTarget<'_>) -> Vec<LocalImage> {
    let Some(path) = t.path else {
        return Vec::new();
    };
    let p = Path::new(path);
    let (Some(dir), Some(stem)) = (p.parent(), p.file_stem().and_then(|s| s.to_str())) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut from = |d: &Path| {
        for f in list(d).into_iter().filter(|f| !f.is_dir) {
            if f.stem.eq_ignore_ascii_case(stem)
                || f.stem.eq_ignore_ascii_case(&format!("{stem}-thumb"))
            {
                out.push(LocalImage {
                    image_type: "Primary",
                    path: f.path,
                });
            }
        }
    };
    from(dir);
    from(&dir.join("metadata"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(dir: &Path, rel: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"img").unwrap();
    }

    fn types(images: &[LocalImage]) -> Vec<(&'static str, String)> {
        images
            .iter()
            .map(|i| {
                (
                    i.image_type,
                    Path::new(&i.path)
                        .file_name()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned(),
                )
            })
            .collect()
    }

    #[test]
    fn movie_folder_images() {
        let d = tempfile::tempdir().unwrap();
        let m = d.path().join("Alien (1979)");
        for f in [
            "Alien (1979)/Alien (1979).mkv",
            "Alien (1979)/poster.jpg",
            "Alien (1979)/poster.png",
            "Alien (1979)/fanart.jpg",
            "Alien (1979)/fanart-1.jpg",
            "Alien (1979)/clearlogo.png",
            "Alien (1979)/landscape.jpg",
            "Alien (1979)/extrafanart/a.jpg",
        ] {
            touch(d.path(), f);
        }
        let path = m.join("Alien (1979).mkv");
        let imgs = local_images(&ImageTarget {
            kind: ItemKind::Movie,
            path: path.to_str(),
            path_is_dir: false,
            in_mixed_folder: false,
            season_number: None,
            season_name: None,
            series_path: None,
        });
        assert_eq!(
            types(&imgs),
            [
                ("Primary", "poster.png".to_owned()),
                ("Logo", "clearlogo.png".to_owned()),
                ("Thumb", "landscape.jpg".to_owned()),
                ("Backdrop", "fanart.jpg".to_owned()),
                ("Backdrop", "fanart-1.jpg".to_owned()),
                ("Backdrop", "a.jpg".to_owned()),
            ]
        );
    }

    #[test]
    fn season_and_episode_images() {
        let d = tempfile::tempdir().unwrap();
        for f in [
            "Show/season01-poster.jpg",
            "Show/season-specials-poster.jpg",
            "Show/Season 1/Show S01E01.mkv",
            "Show/Season 1/Show S01E01-thumb.jpg",
        ] {
            touch(d.path(), f);
        }
        let series = d.path().join("Show");
        let season = |n: i32, name: &str| {
            local_images(&ImageTarget {
                kind: ItemKind::Season,
                path: None,
                path_is_dir: true,
                in_mixed_folder: false,
                season_number: Some(n),
                season_name: Some(name),
                series_path: series.to_str(),
            })
        };
        assert_eq!(
            types(&season(1, "Season 1")),
            [("Primary", "season01-poster.jpg".to_owned())]
        );
        assert_eq!(
            types(&season(0, "Specials")),
            [("Primary", "season-specials-poster.jpg".to_owned())]
        );
        let ep = series.join("Season 1/Show S01E01.mkv");
        let imgs = local_images(&ImageTarget {
            kind: ItemKind::Episode,
            path: ep.to_str(),
            path_is_dir: false,
            in_mixed_folder: false,
            season_number: None,
            season_name: None,
            series_path: None,
        });
        assert_eq!(
            types(&imgs),
            [("Primary", "Show S01E01-thumb.jpg".to_owned())]
        );
    }
}
