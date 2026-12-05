//! Pictures for the library tiles on the home screen (My Media), made as
//! Jellyfin's `CollectionFolderImageProvider` makes them: a random item's
//! backdrop (or poster) across the top of a 960x540 PNG, darkened, with the
//! library's name in large white bold letters across the middle.
//!
//! A library gets one only when it has no Primary image: one a person
//! uploaded or one imported from the old server stays. Like upstream, a made
//! picture is kept until it is removed or the library is renamed; it is not
//! remade on every scan.

use std::path::{Path, PathBuf};

use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};
use image::{Rgba, RgbaImage};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{ImageRecord, ItemQuery, ItemSort, StoredImage};

use crate::state::AppState;

/// The image source for made pictures.
pub(crate) const SOURCE: &str = "generated";

/// Upstream's size for a library picture.
const WIDTH: u32 = 960;
const HEIGHT: u32 = 540;
/// Upstream's text size, and its darkening layer (black at 0x78 alpha).
const TEXT_SIZE: f32 = 112.0;
const SHADE: u8 = 0x78;
/// How many random items upstream picks from.
const CANDIDATES: u32 = 8;

/// Jellyfin's default bold sans-serif. DejaVu is what a Debian-based
/// Jellyfin image falls back to; the licence is next to the file.
static FONT: &[u8] = include_bytes!("../assets/DejaVuSans-Bold.ttf");

/// The tiles that can get a picture: each library, Collections and
/// Playlists, with what to pick a picture from.
struct Tile {
    id: JfId,
    name: String,
    kinds: Vec<ItemKind>,
    /// Pick from items under the tile (libraries); otherwise from any item
    /// of the kinds (Collections, Playlists).
    under: bool,
}

/// What upstream picks a library's picture from, by library type.
fn kinds_for(collection_type: Option<&str>) -> Vec<ItemKind> {
    match collection_type {
        Some("movies") => vec![ItemKind::Movie],
        Some("tvshows") => vec![ItemKind::Series],
        Some("music") => vec![ItemKind::MusicAlbum],
        Some("boxsets") => vec![ItemKind::BoxSet],
        Some("homevideos" | "photos" | "musicvideos") => vec![ItemKind::Video],
        _ => vec![
            ItemKind::Video,
            ItemKind::Audio,
            ItemKind::Movie,
            ItemKind::Series,
        ],
    }
}

async fn tiles(state: &AppState) -> jf_db::Result<Vec<Tile>> {
    let mut out: Vec<Tile> = state
        .db
        .libraries()
        .await?
        .into_iter()
        .filter(|l| l.collection_type.as_deref() != Some("boxsets"))
        .map(|l| Tile {
            id: l.id,
            kinds: kinds_for(l.collection_type.as_deref()),
            name: l.name,
            under: true,
        })
        .collect();
    let folders = [
        (jf_db::collections_folder_id(), ItemKind::BoxSet),
        (jf_db::playlists_folder_id(), ItemKind::Playlist),
    ];
    for (id, kind) in folders {
        if let Some(item) = state.db.item(id).await? {
            out.push(Tile {
                id,
                name: item.name,
                kinds: vec![kind],
                under: false,
            });
        }
    }
    Ok(out)
}

/// Give every tile without a picture one, where its items have art.
/// Returns how many were made.
pub(crate) async fn fill_missing(state: &AppState) -> usize {
    let tiles = match tiles(state).await {
        Ok(t) => t,
        Err(e) => {
            tracing::warn!(error = %e, "listing libraries for their pictures");
            return 0;
        }
    };
    let mut made = 0;
    for tile in tiles {
        match fill_one(state, &tile, false).await {
            Ok(true) => made += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!(library = %tile.name, error = %e, "library picture"),
        }
    }
    made
}

/// Make the picture for one tile again (after a rename, or when a person
/// removed theirs), unless it has one a person chose.
pub(crate) async fn remake(state: &AppState, id: JfId) {
    let Ok(tiles) = tiles(state).await else {
        return;
    };
    if let Some(tile) = tiles.into_iter().find(|t| t.id == id)
        && let Err(e) = fill_one(state, &tile, true).await
    {
        tracing::warn!(library = %tile.name, error = %e, "library picture");
    }
}

/// Whether the tile has a Primary image to keep: any not made here, or a
/// made one whose file is still there (unless `again`).
fn keeps(images: &[StoredImage], again: bool) -> bool {
    images.iter().any(|i| {
        i.image_type == "Primary"
            && (i.source != SOURCE || (!again && Path::new(&i.path).is_file()))
    })
}

async fn fill_one(state: &AppState, tile: &Tile, again: bool) -> Result<bool, String> {
    let current = state
        .db
        .item_images(tile.id)
        .await
        .map_err(|e| e.to_string())?;
    if keeps(&current, again) {
        return Ok(false);
    }
    let sources = candidates(state, tile).await.map_err(|e| e.to_string())?;
    if sources.is_empty() {
        return Ok(false);
    }
    let name = tile.name.clone();
    let png = tokio::task::spawn_blocking(move || {
        let picked = sources.iter().find_map(|p| image::open(p).ok())?;
        let img = render(&picked.to_rgba8(), &name);
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).ok()?;
        Some(out.into_inner())
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(png) = png else {
        return Ok(false);
    };
    let dir = state.config.image_dir().join(SOURCE).join(tile.id.to_n());
    let path = dir.join(format!("primary-{}.png", uuid::Uuid::new_v4().simple()));
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| e.to_string())?;
    tokio::fs::write(&path, &png)
        .await
        .map_err(|e| e.to_string())?;
    #[allow(clippy::cast_possible_wrap, reason = "fixed small sizes")]
    let record = ImageRecord {
        image_type: "Primary".into(),
        path: path.to_string_lossy().into_owned(),
        width: Some(WIDTH as i32),
        height: Some(HEIGHT as i32),
        blurhash: None,
        modified_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
    };
    state
        .db
        .replace_images(tile.id, SOURCE, &[record])
        .await
        .map_err(|e| e.to_string())?;
    // The made picture this one replaces.
    for old in current.iter().filter(|i| i.source == SOURCE) {
        let _ = tokio::fs::remove_file(&old.path).await;
    }
    state
        .hub
        .library_changed(tile.id, &[], &[tile.id], &[])
        .await;
    tracing::info!(library = %tile.name, "library picture made");
    Ok(true)
}

/// Image files to make the picture from, best first: up to eight random
/// items with a poster, each giving its backdrop, else poster, else thumb
/// (upstream's `GetStripCollageImagePaths`).
async fn candidates(state: &AppState, tile: &Tile) -> jf_db::Result<Vec<PathBuf>> {
    let playlists = tile.kinds == [ItemKind::Playlist];
    let (items, _) = state
        .db
        .query_items(&ItemQuery {
            parent_id: tile.under.then_some(tile.id),
            recursive: tile.under,
            include_kinds: tile.kinds.clone(),
            image_types: vec!["Primary".into()],
            sort: vec![(ItemSort::Random, false)],
            // Playlists are filtered below, so look at more of them.
            limit: Some(if playlists { 200 } else { CANDIDATES }),
            ..ItemQuery::default()
        })
        .await?;
    let mut ids: Vec<JfId> = items.iter().map(|i| i.id).collect();
    // The Playlists tile is shared by every user, so it only shows a
    // public playlist's art, never a private one's.
    if playlists {
        let mut public = Vec::new();
        for id in ids {
            if state
                .db
                .playlist_info(id)
                .await?
                .is_some_and(|p| p.is_public)
            {
                public.push(id);
                if public.len() >= CANDIDATES as usize {
                    break;
                }
            }
        }
        ids = public;
    }
    let images = state.db.images_for(&ids).await?;
    Ok(ids
        .iter()
        .filter_map(|id| {
            let imgs = images.get(id)?;
            ["Backdrop", "Primary", "Thumb"].iter().find_map(|t| {
                imgs.iter()
                    .filter(|i| i.image_type == *t && i.idx == 0)
                    .map(|i| PathBuf::from(&i.path))
                    .find(|p| p.is_file())
            })
        })
        .collect())
}

/// Draw the picture: `backdrop` scaled to the full width and placed at the
/// top, the darkening layer, then `name` centred.
pub(crate) fn render(backdrop: &RgbaImage, name: &str) -> RgbaImage {
    let mut out = RgbaImage::from_pixel(WIDTH, HEIGHT, Rgba([0, 0, 0, 255]));
    let (w, h) = backdrop.dimensions();
    if w > 0 && h > 0 {
        let scaled_h = u32::try_from(u64::from(WIDTH) * u64::from(h) / u64::from(w))
            .unwrap_or(HEIGHT)
            .max(1);
        let scaled = image::imageops::resize(
            backdrop,
            WIDTH,
            scaled_h,
            image::imageops::FilterType::Triangle,
        );
        image::imageops::overlay(&mut out, &scaled, 0, 0);
    }
    let keep = 255 - u32::from(SHADE);
    for p in out.pixels_mut() {
        for c in &mut p.0[..3] {
            #[allow(clippy::cast_possible_truncation, reason = "at most 255")]
            {
                *c = (u32::from(*c) * keep / 255) as u8;
            }
            // Opaque, as Skia's black canvas is.
        }
        p.0[3] = 255;
    }
    draw_name(&mut out, name.trim());
    out
}

fn draw_name(img: &mut RgbaImage, name: &str) {
    if name.is_empty() {
        return;
    }
    let Ok(font) = FontRef::try_from_slice(FONT) else {
        return;
    };
    // Skia's text size is the em size; ab_glyph scales by the font height.
    let em = |size: f32| {
        let units = font.units_per_em().unwrap_or(2048.0);
        PxScale::from(size * font.height_unscaled() / units)
    };
    let mut size = TEXT_SIZE;
    #[allow(clippy::cast_precision_loss, reason = "small sizes")]
    let width = WIDTH as f32;
    #[allow(clippy::cast_precision_loss, reason = "small sizes")]
    let height = HEIGHT as f32;
    let mut advance = text_width(&font.as_scaled(em(size)), name);
    // Upstream: when wider than 95% of the picture, shrink to 90%.
    if advance > width * 0.95 {
        size = 0.9 * width * size / advance;
        advance = text_width(&font.as_scaled(em(size)), name);
    }
    let scaled = font.as_scaled(em(size));
    let x_height = font
        .outline_glyph(scaled.scaled_glyph('x'))
        .map_or(size * 0.55, |g| {
            let b = g.px_bounds();
            b.max.y - b.min.y
        });
    let baseline = height / 2.0 + x_height / 2.0;
    let mut x = (width - advance) / 2.0;
    let mut prev = None;
    for c in name.chars() {
        let id = scaled.glyph_id(c);
        if let Some(p) = prev {
            x += scaled.kern(p, id);
        }
        let glyph = id.with_scale_and_position(scaled.scale(), point(x, baseline));
        x += scaled.h_advance(id);
        prev = Some(id);
        let Some(outline) = font.outline_glyph(glyph) else {
            continue;
        };
        let b = outline.px_bounds();
        outline.draw(|gx, gy, cov| {
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "checked against the picture's size"
            )]
            let (px, py) = ((b.min.x + gx as f32) as i64, (b.min.y + gy as f32) as i64);
            let (Ok(px), Ok(py)) = (u32::try_from(px), u32::try_from(py)) else {
                return;
            };
            if px >= img.width() || py >= img.height() {
                return;
            }
            let p = img.get_pixel_mut(px, py);
            let a = cov.clamp(0.0, 1.0);
            for c in &mut p.0[..3] {
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "blend stays in 0..=255"
                )]
                {
                    *c = (f32::from(*c) * (1.0 - a) + 255.0 * a).round() as u8;
                }
            }
        });
    }
}

fn text_width<F: Font>(font: &ab_glyph::PxScaleFont<&F>, text: &str) -> f32 {
    let mut w = 0.0;
    let mut prev = None;
    for c in text.chars() {
        let id = font.glyph_id(c);
        if let Some(p) = prev {
            w += font.kern(p, id);
        }
        w += font.h_advance(id);
        prev = Some(id);
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(source: &str, path: &str) -> StoredImage {
        StoredImage {
            image_type: "Primary".into(),
            idx: 0,
            path: path.into(),
            width: None,
            height: None,
            blurhash: None,
            modified_at: String::new(),
            source: source.into(),
        }
    }

    #[test]
    fn a_picture_a_person_chose_is_kept() {
        assert!(keeps(&[stored("user", "/nope")], true));
        assert!(keeps(&[stored("imported", "/nope")], false));
        // A made one whose file is gone is made again.
        assert!(!keeps(&[stored(SOURCE, "/nope")], false));
        assert!(!keeps(&[], false));
    }

    #[test]
    fn library_types_pick_upstreams_items() {
        assert_eq!(kinds_for(Some("movies")), vec![ItemKind::Movie]);
        assert_eq!(kinds_for(Some("tvshows")), vec![ItemKind::Series]);
        assert_eq!(kinds_for(Some("music")), vec![ItemKind::MusicAlbum]);
        assert!(kinds_for(None).contains(&ItemKind::Movie));
    }

    #[test]
    fn the_picture_is_darkened_with_the_name_centred() {
        let backdrop = RgbaImage::from_pixel(1920, 1080, Rgba([200, 100, 50, 255]));
        let img = render(&backdrop, "Movies");
        assert_eq!(img.dimensions(), (WIDTH, HEIGHT));
        // A corner: the backdrop, darkened by upstream's layer.
        let corner = img.get_pixel(2, 2).0;
        assert_eq!(corner, [105, 52, 26, 255]);
        // White letters in the middle band, none at the edges.
        let row = HEIGHT / 2;
        let white = (0..WIDTH)
            .filter(|&x| img.get_pixel(x, row).0[0] > 250)
            .collect::<Vec<_>>();
        assert!(!white.is_empty());
        let (first, last) = (white[0], white[white.len() - 1]);
        assert!(first > 100 && last < WIDTH - 100, "{first}..{last}");
        // Roughly centred.
        let mid = i64::from(first + last) / 2;
        assert!((mid - i64::from(WIDTH / 2)).abs() < 30, "{mid}");
    }

    #[test]
    fn a_long_name_shrinks_to_fit() {
        let backdrop = RgbaImage::from_pixel(100, 100, Rgba([0, 0, 0, 255]));
        let img = render(&backdrop, "A Very Long Library Name Indeed For Testing");
        let row = HEIGHT / 2;
        let white: Vec<u32> = (0..WIDTH)
            .filter(|&x| img.get_pixel(x, row).0[0] > 200)
            .collect();
        assert!(!white.is_empty());
        assert!(white[0] >= 30 && *white.last().unwrap() <= WIDTH - 30);
    }

    #[test]
    fn a_wide_backdrop_leaves_black_below() {
        let backdrop = RgbaImage::from_pixel(3000, 1000, Rgba([255, 255, 255, 255]));
        let img = render(&backdrop, "");
        assert!(img.get_pixel(5, 5).0[0] > 100);
        assert_eq!(img.get_pixel(5, HEIGHT - 2).0, [0, 0, 0, 255]);
    }
}
