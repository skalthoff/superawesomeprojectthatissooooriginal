//! Trickplay: the thumbnails a player shows above the seek bar.
//!
//! Laid out as Jellyfin lays them out, so tiles from an old Jellyfin can be
//! reused as they are: `<root>/<id[..2]>/<id>/<width> - <cols>x<rows>/<n>.jpg`,
//! where `<id>` is the item id with dashes and each JPEG is a grid of
//! `cols` x `rows` thumbnails, one every `interval` ms, row by row.
//!
//! Clients find the tile sets in the item's `Trickplay` field and fetch
//! tiles from `/Videos/{id}/Trickplay/{width}/{n}.jpg` (Jellyfin Web) or
//! through the HLS image playlist `tiles.m3u8` (the apps).

mod generate;
mod worker;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use jf_core::id::JfId;
pub use jf_db::TrickplayInfo;

pub use generate::{Generator, Thumbs};
pub use worker::{Progress, Worker};

/// The folder holding every tile set of an item.
#[must_use]
pub fn item_dir(root: &Path, item: JfId) -> PathBuf {
    let d = item.0.hyphenated().to_string();
    root.join(&d[..2]).join(d)
}

/// The folder of one tile set, as upstream names it.
#[must_use]
pub fn set_dir(root: &Path, item: JfId, width: i64, tile_width: i64, tile_height: i64) -> PathBuf {
    item_dir(root, item).join(set_name(width, tile_width, tile_height))
}

/// `"320 - 10x10"`.
#[must_use]
pub fn set_name(width: i64, tile_width: i64, tile_height: i64) -> String {
    format!("{width} - {tile_width}x{tile_height}")
}

/// One tile's file.
#[must_use]
pub fn tile_path(root: &Path, item: JfId, info: &TrickplayInfo, index: u32) -> PathBuf {
    set_dir(root, item, info.width, info.tile_width, info.tile_height).join(format!("{index}.jpg"))
}

/// Where a library with `SaveTrickplayWithMedia` keeps a video's tile
/// sets: `movie.trickplay/` beside `movie.mkv`, as upstream.
#[must_use]
pub fn media_dir(media_path: &str) -> PathBuf {
    Path::new(media_path).with_extension("trickplay")
}

/// A tile's file: in the data folder, or else beside the media.
#[must_use]
pub fn find_tile(
    root: &Path,
    item: JfId,
    media_path: Option<&str>,
    info: &TrickplayInfo,
    index: u32,
) -> Option<PathBuf> {
    let file = format!("{index}.jpg");
    let name = set_name(info.width, info.tile_width, info.tile_height);
    let ours = item_dir(root, item).join(&name).join(&file);
    if ours.is_file() {
        return Some(ours);
    }
    let beside = media_dir(media_path?).join(name).join(file);
    beside.is_file().then_some(beside)
}

/// Move a tile folder to `to`, replacing what is there. A rename where it
/// can; across file systems, a copy into `<to>.part` renamed into place,
/// so a half-written set is never served.
///
/// # Errors
/// If `to` can't be written (a read-only media mount); `from` is then left
/// as it was.
pub async fn place_set(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(p) = to.parent() {
        tokio::fs::create_dir_all(p).await?;
    }
    let _ = tokio::fs::remove_dir_all(to).await;
    if tokio::fs::rename(from, to).await.is_ok() {
        return Ok(());
    }
    let part = to.with_extension("part");
    let _ = tokio::fs::remove_dir_all(&part).await;
    let copied = async {
        tokio::fs::create_dir_all(&part).await?;
        let mut rd = tokio::fs::read_dir(from).await?;
        while let Some(e) = rd.next_entry().await? {
            if e.file_type().await?.is_file() {
                tokio::fs::copy(e.path(), part.join(e.file_name())).await?;
            }
        }
        tokio::fs::rename(&part, to).await
    }
    .await;
    if let Err(e) = copied {
        let _ = tokio::fs::remove_dir_all(&part).await;
        return Err(e);
    }
    let _ = tokio::fs::remove_dir_all(from).await;
    Ok(())
}

/// How many tile images a set has.
#[must_use]
pub fn tile_count(info: &TrickplayInfo) -> i64 {
    let per = (info.tile_width * info.tile_height).max(1);
    (info.thumbnail_count + per - 1) / per
}

/// The HLS image playlist (`EXT-X-IMAGES-ONLY`) of a tile set, as upstream
/// writes it: one entry per tile, each covering its thumbnails' time.
#[must_use]
pub fn hls_playlist(info: &TrickplayInfo, media_source: JfId, api_key: &str) -> Option<String> {
    if info.thumbnail_count <= 0 {
        return None;
    }
    let per = info.tile_width * info.tile_height;
    let thumb = info.interval_ms as f64 / 1000.0;
    let tiles = tile_count(info);
    let mut s = String::with_capacity(128 + tiles as usize * 96);
    s.push_str("#EXTM3U\n");
    let _ = writeln!(s, "#EXT-X-TARGETDURATION:{tiles}");
    s.push_str(
        "#EXT-X-VERSION:7\n#EXT-X-MEDIA-SEQUENCE:1\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-IMAGES-ONLY\n",
    );
    for i in 0..tiles {
        let n = if i == tiles - 1 {
            info.thumbnail_count - i * per
        } else {
            per
        };
        let _ = writeln!(s, "#EXTINF:{},", num(thumb * n as f64));
        let _ = writeln!(
            s,
            "#EXT-X-TILES:RESOLUTION={}x{},LAYOUT={}x{},DURATION={}",
            info.width,
            info.height,
            info.tile_width,
            info.tile_height,
            num(thumb)
        );
        let _ = writeln!(
            s,
            "{i}.jpg?MediaSourceId={}&ApiKey={api_key}",
            media_source.to_n()
        );
    }
    s.push_str("#EXT-X-ENDLIST\n");
    Some(s)
}

/// .NET's `{0:0.###}`: up to three decimals, no trailing zeros.
fn num(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    s.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(count: i64) -> TrickplayInfo {
        TrickplayInfo {
            width: 320,
            height: 180,
            tile_width: 10,
            tile_height: 10,
            thumbnail_count: count,
            interval_ms: 10_000,
            bandwidth: 12_345,
        }
    }

    #[test]
    fn layout_matches_upstream() {
        let id: JfId = "6f3c2a1e0b4d4c5e9f8a7b6c5d4e3f2a".parse().unwrap();
        assert_eq!(
            tile_path(Path::new("/data/trickplay"), id, &info(5), 3),
            Path::new("/data/trickplay/6f/6f3c2a1e-0b4d-4c5e-9f8a-7b6c5d4e3f2a/320 - 10x10/3.jpg")
        );
    }

    #[test]
    fn playlist_like_upstream() {
        let id: JfId = "6f3c2a1e0b4d4c5e9f8a7b6c5d4e3f2a".parse().unwrap();
        let p = hls_playlist(&info(250), id, "tok").unwrap();
        let want = "#EXTM3U\n#EXT-X-TARGETDURATION:3\n#EXT-X-VERSION:7\n#EXT-X-MEDIA-SEQUENCE:1\n\
#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-IMAGES-ONLY\n\
#EXTINF:1000,\n#EXT-X-TILES:RESOLUTION=320x180,LAYOUT=10x10,DURATION=10\n\
0.jpg?MediaSourceId=6f3c2a1e0b4d4c5e9f8a7b6c5d4e3f2a&ApiKey=tok\n\
#EXTINF:1000,\n#EXT-X-TILES:RESOLUTION=320x180,LAYOUT=10x10,DURATION=10\n\
1.jpg?MediaSourceId=6f3c2a1e0b4d4c5e9f8a7b6c5d4e3f2a&ApiKey=tok\n\
#EXTINF:500,\n#EXT-X-TILES:RESOLUTION=320x180,LAYOUT=10x10,DURATION=10\n\
2.jpg?MediaSourceId=6f3c2a1e0b4d4c5e9f8a7b6c5d4e3f2a&ApiKey=tok\n#EXT-X-ENDLIST\n";
        assert_eq!(p, want);
        assert!(hls_playlist(&info(0), id, "tok").is_none());
    }

    #[test]
    fn decimals() {
        assert_eq!(num(10.0), "10");
        assert_eq!(num(2.5), "2.5");
        assert_eq!(num(1.0 / 3.0), "0.333");
    }
}
