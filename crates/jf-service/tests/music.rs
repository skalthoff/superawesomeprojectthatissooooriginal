//! Refreshing a music library made of real (silent) audio files: tags,
//! album roll-ups, artist links, lyrics files, embedded art, and rescans
//! that read only what changed.

use std::path::{Path, PathBuf};
use std::process::Command;

use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{Db, ItemQuery, LinkType};
use jf_media::Prober;
use jf_music::names::{artist_id, music_genre_id};
use jf_service::{MusicOptions, Refresher};

/// One second of silence at `rel`, tagged with `meta`.
fn track(root: &Path, rel: &str, meta: &[(&str, &str)]) -> PathBuf {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=44100:cl=stereo",
    ])
    .args(["-t", "1"]);
    if rel.ends_with(".mp3") {
        cmd.args(["-c:a", "libmp3lame", "-id3v2_version", "4"]);
    }
    for (k, v) in meta {
        cmd.arg("-metadata").arg(format!("{k}={v}"));
    }
    assert!(cmd.arg(&p).status().unwrap().success());
    p
}

/// An MP3 with a cover picture inside.
fn track_with_art(root: &Path, rel: &str, meta: &[(&str, &str)]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let png = root.join("cover-src.png");
    assert!(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=4x4"
            ])
            .args(["-frames:v", "1"])
            .arg(&png)
            .status()
            .unwrap()
            .success()
    );
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=44100:cl=mono",
        "-i",
    ])
    .arg(&png)
    .args([
        "-t",
        "1",
        "-map",
        "0:a",
        "-map",
        "1:v",
        "-c:a",
        "libmp3lame",
        "-c:v",
        "png",
        "-id3v2_version",
        "3",
        "-disposition:v",
        "attached_pic",
    ]);
    for (k, v) in meta {
        cmd.arg("-metadata").arg(format!("{k}={v}"));
    }
    assert!(cmd.arg(&p).status().unwrap().success());
    std::fs::remove_file(png).unwrap();
}

async fn by_path(db: &Db, p: &Path) -> jf_db::Item {
    db.item_by_path(p.to_str().unwrap())
        .await
        .unwrap()
        .unwrap_or_else(|| panic!("no item at {}", p.display()))
}

#[tokio::test]
async fn music_library_refresh() {
    let media = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let r = media.path();

    // An artist folder with an album: tags agree on the album artist.
    for (n, title) in [(1, "Tired of Sex"), (2, "Getchoo")] {
        track(
            r,
            &format!("Weezer/Pinkerton/0{n} {title}.flac"),
            &[
                ("title", title),
                ("album", "Pinkerton"),
                ("artist", "Weezer"),
                ("album_artist", "Weezer"),
                ("genre", "Rock"),
                ("track", &n.to_string()),
                ("date", "1996"),
                (
                    "MUSICBRAINZ_ALBUMID",
                    "aaaaaaaa-0000-0000-0000-000000000001",
                ),
            ],
        );
    }
    std::fs::write(r.join("Weezer/Pinkerton/folder.jpg"), b"jpg").unwrap();
    std::fs::write(
        r.join("Weezer/Pinkerton/01 Tired of Sex.lrc"),
        b"[00:01.00]Hi",
    )
    .unwrap();
    // A compilation: two artists, one album artist, art inside the file.
    track_with_art(
        r,
        "Hits/01.mp3",
        &[
            ("title", "One"),
            ("album", "Hits"),
            ("artist", "Ann"),
            ("album_artist", "Various Artists"),
            ("genre", "Pop"),
            ("track", "1"),
        ],
    );
    track(
        r,
        "Hits/02.mp3",
        &[
            ("title", "Two"),
            ("album", "Hits"),
            ("artist", "Bob"),
            ("album_artist", "Various Artists"),
            ("genre", "Pop"),
            ("track", "2"),
        ],
    );

    let db = Db::open_in_memory().await.unwrap();
    let lib = db
        .create_library(
            "Music",
            Some("music"),
            &[r.to_str().unwrap().to_owned()],
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    let art_dir = data.path().join("art");
    let refresher =
        Refresher::new(db.clone(), Prober::new("ffprobe", 2)).with_music(MusicOptions {
            art_dir: art_dir.clone(),
            concurrency: 4,
        });

    let report = refresher.refresh_library(lib.id).await.unwrap();
    assert_eq!(report.music.tags_read, 4, "{report:?}");
    assert_eq!(report.music.tags_failed, 0);
    assert_eq!(report.music.albums_rolled_up, 2);
    assert_eq!(report.music.lyrics_changed, 1);
    assert_eq!(report.music.art_found, 1, "only Hits lacks a folder image");
    assert_eq!(
        report.probed, 0,
        "tag reads replace ffprobe for these files"
    );

    // Tracks.
    let t1 = by_path(&db, &r.join("Weezer/Pinkerton/01 Tired of Sex.flac")).await;
    assert_eq!(t1.kind, ItemKind::Audio);
    assert_eq!(t1.name, "Tired of Sex");
    assert_eq!(t1.index_number, Some(1));
    assert_eq!(t1.production_year, Some(1996));
    assert!(t1.run_time_ticks.unwrap() > 9_000_000);
    assert_eq!(t1.metadata["Album"], "Pinkerton");
    assert_eq!(t1.metadata["Artists"], serde_json::json!(["Weezer"]));
    let info = t1.media_info.as_ref().unwrap();
    assert_eq!(info["Streams"][0]["Codec"], "flac");

    // Albums rolled up from their tracks.
    let pinkerton = by_path(&db, &r.join("Weezer/Pinkerton")).await;
    assert_eq!(pinkerton.kind, ItemKind::MusicAlbum);
    assert_eq!(
        pinkerton.metadata["AlbumArtists"],
        serde_json::json!(["Weezer"])
    );
    assert_eq!(pinkerton.production_year, Some(1996));
    // Both tracks are the same length.
    assert_eq!(
        pinkerton.run_time_ticks,
        Some(t1.run_time_ticks.unwrap() * 2)
    );
    let hits = by_path(&db, &r.join("Hits")).await;
    assert_eq!(hits.name, "Hits");
    assert_eq!(hits.metadata["Artists"], serde_json::json!(["Ann", "Bob"]));
    assert_eq!(
        hits.metadata["AlbumArtists"],
        serde_json::json!(["Various Artists"])
    );

    // Links: "Weezer" tags point at the artist folder; the compilation's
    // artists are by-name items with upstream's ids.
    let weezer = by_path(&db, &r.join("Weezer")).await;
    assert_eq!(weezer.kind, ItemKind::MusicArtist);
    let links = db.links_for(&[pinkerton.id, hits.id, t1.id]).await.unwrap();
    let album_artist = |id: JfId| {
        links[&id]
            .iter()
            .filter(|l| l.link_type == LinkType::AlbumArtist)
            .map(|l| l.target_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(album_artist(pinkerton.id), [weezer.id]);
    assert_eq!(album_artist(t1.id), [weezer.id]);
    assert_eq!(album_artist(hits.id), [artist_id("Various Artists")]);
    let va = db
        .item(artist_id("Various Artists"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(va.kind, ItemKind::MusicArtist);
    assert_eq!(va.name, "Various Artists");
    assert!(va.library_id.is_none());
    let pop = db.item(music_genre_id("Pop")).await.unwrap().unwrap();
    assert_eq!(pop.kind, ItemKind::MusicGenre);
    assert!(db.item(artist_id("Ann")).await.unwrap().is_some());

    // Lyrics file and art.
    let lyric = lyric_path(&db, t1.id).await;
    assert!(lyric.unwrap().ends_with("01 Tired of Sex.lrc"));
    let hits_images = db.item_images(hits.id).await.unwrap();
    assert_eq!(hits_images.len(), 1);
    assert_eq!(hits_images[0].source, "embedded");
    assert!(Path::new(&hits_images[0].path).starts_with(&art_dir));
    assert!(
        std::fs::read(&hits_images[0].path)
            .unwrap()
            .starts_with(b"\x89PNG")
    );
    let pk_images = db.item_images(pinkerton.id).await.unwrap();
    assert_eq!(pk_images[0].source, "local");

    // A rescan of an unchanged library reads nothing.
    let again = refresher.refresh_library(lib.id).await.unwrap();
    assert_eq!(again.music, jf_service::MusicReport::default(), "{again:?}");

    // Retag one track, delete another: only that file is read, and the
    // album roll-up follows. Ann disappears with her track. The retagged
    // track's year is locked, so the new date tag doesn't replace it.
    let two = by_path(&db, &r.join("Hits/02.mp3")).await;
    assert_eq!(two.production_year, None);
    db.set_locked_fields(two.id, &["ProductionYear".to_owned()])
        .await
        .unwrap();
    track(
        r,
        "Hits/02.mp3",
        &[
            ("title", "Two (Remix)"),
            ("album", "Hits"),
            ("artist", "Bob"),
            ("album_artist", "Various Artists"),
            ("track", "2"),
            ("date", "2001"),
        ],
    );
    std::fs::remove_file(r.join("Hits/01.mp3")).unwrap();
    let third = refresher.refresh_library(lib.id).await.unwrap();
    assert_eq!(third.music.tags_read, 1, "{third:?}");
    assert_eq!(third.music.albums_rolled_up, 1);
    assert_eq!(third.music.names_removed, 2, "Ann and the Pop genre");
    let two = by_path(&db, &r.join("Hits/02.mp3")).await;
    assert_eq!(two.name, "Two (Remix)");
    assert_eq!(two.production_year, None, "locked");
    assert_eq!(two.index_number, Some(2));
    let hits = by_path(&db, &r.join("Hits")).await;
    assert_eq!(hits.metadata["Artists"], serde_json::json!(["Bob"]));
    assert!(db.item(artist_id("Ann")).await.unwrap().is_none());

    // Browsing albums by kind works through the general item query.
    let (albums, n) = db
        .query_items(&ItemQuery {
            parent_id: Some(lib.id),
            recursive: true,
            include_kinds: vec![ItemKind::MusicAlbum],
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(albums[0].name, "Hits");
}

async fn lyric_path(db: &Db, id: JfId) -> Option<String> {
    let lib = db.item(id).await.unwrap().unwrap().library_id.unwrap();
    let rows = db.lyric_rows(lib).await.unwrap();
    rows.into_iter()
        .find(|r| r.id == id.to_n())
        .unwrap()
        .lyric_path
}
