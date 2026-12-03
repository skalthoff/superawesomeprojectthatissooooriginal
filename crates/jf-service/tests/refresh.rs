//! A full library refresh against real files: scan, NFO, images, ffprobe.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use jf_core::item::ItemKind;
use jf_db::{Db, ItemQuery};
use jf_media::Prober;
use jf_service::{RefreshError, Refresher};

fn have(cmd: &str) -> bool {
    Command::new(cmd).arg("-version").output().is_ok()
}

fn write(root: &Path, rel: &str, body: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

/// A two-second video, or a stub file when ffmpeg is missing.
fn video(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    if have("ffmpeg") {
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc=duration=2:size=320x240:rate=24")
            .args(["-c:v", "libx264"])
            .arg(&p)
            .status()
            .unwrap()
            .success();
        assert!(ok);
    } else {
        std::fs::write(p, b"not a video").unwrap();
    }
}

const NFO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<movie>
  <title>Alien</title>
  <year>1979</year>
  <plot>In space, no one can hear you scream.</plot>
  <genre>Horror</genre>
  <uniqueid type="tmdb">348</uniqueid>
  <actor><name>Sigourney Weaver</name><role>Ripley</role></actor>
</movie>"#;

async fn movies(db: &Db) -> Vec<jf_db::Item> {
    db.query_items(&ItemQuery {
        recursive: true,
        include_kinds: vec![ItemKind::Movie],
        ..ItemQuery::default()
    })
    .await
    .unwrap()
    .0
}

#[tokio::test]
async fn refresh_reads_nfo_images_and_streams() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    video(r, "Alien (1979)/Alien (1979).mkv");
    write(r, "Alien (1979)/movie.nfo", NFO.as_bytes());
    write(r, "Alien (1979)/poster.jpg", b"jpg");
    write(r, "Alien (1979)/fanart.jpg", b"jpg");

    let db = Db::open_in_memory().await.unwrap();
    let root = r.to_str().unwrap().to_owned();
    let lib = db
        .create_library("Movies", Some("movies"), &[root], &serde_json::json!({}))
        .await
        .unwrap();
    let refresher = Refresher::new(db.clone(), Prober::new("ffprobe", 2));

    let report = refresher.refresh_library(lib.id).await.unwrap();
    assert_eq!(report.scan.added, 1);
    assert_eq!(report.local_updated, 1);
    assert!(!refresher.is_running(lib.id));

    let m = &movies(&db).await[0];
    assert_eq!(m.name, "Alien");
    assert_eq!(m.production_year, Some(1979));
    assert_eq!(
        m.overview.as_deref(),
        Some("In space, no one can hear you scream.")
    );
    assert_eq!(m.metadata["Genres"], serde_json::json!(["Horror"]));
    assert_eq!(m.metadata["ProviderIds"]["Tmdb"], "348");
    assert_eq!(m.metadata["People"][0]["Name"], "Sigourney Weaver");

    let images = db.item_images(m.id).await.unwrap();
    let types: Vec<(&str, i64)> = images
        .iter()
        .map(|i| (i.image_type.as_str(), i.idx))
        .collect();
    assert_eq!(types, [("Backdrop", 0), ("Primary", 0)]);

    if have("ffprobe") {
        assert_eq!((report.probed, report.probe_failed), (1, 0));
        let info = m.media_info.as_ref().unwrap();
        assert_eq!(info["Streams"][0]["Codec"], "h264");
        assert!(m.run_time_ticks.unwrap() > 15_000_000);
    }

    // Nothing changed: nothing is read or probed again.
    let again = refresher.refresh_library(lib.id).await.unwrap();
    assert_eq!((again.local_updated, again.probed), (0, 0));
    assert_eq!(again.scan.added, 0);

    // A new poster is picked up; the NFO still names the movie.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::remove_file(r.join("Alien (1979)/poster.jpg")).unwrap();
    write(r, "Alien (1979)/folder.jpg", b"jpg2");
    let third = refresher.refresh_library(lib.id).await.unwrap();
    assert_eq!(third.local_updated, 1);
    let m = &movies(&db).await[0];
    assert_eq!(m.name, "Alien");
    let images = db.item_images(m.id).await.unwrap();
    assert!(
        images
            .iter()
            .any(|i| i.image_type == "Primary" && i.path.ends_with("folder.jpg"))
    );
}

#[tokio::test]
async fn refresh_refuses_missing_folder_and_keeps_items() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path().join("lib");
    write(&r, "Movie (2000)/Movie (2000).mkv", b"x");
    let db = Db::open_in_memory().await.unwrap();
    let lib = db
        .create_library(
            "Movies",
            Some("movies"),
            &[r.to_str().unwrap().to_owned()],
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    let refresher = Refresher::new(db.clone(), Prober::new("ffprobe", 1));
    refresher.refresh_library(lib.id).await.unwrap();
    assert_eq!(movies(&db).await.len(), 1);

    std::fs::rename(&r, dir.path().join("unmounted")).unwrap();
    let err = refresher.refresh_library(lib.id).await.unwrap_err();
    assert!(matches!(err, RefreshError::Scan(_)), "{err}");
    assert_eq!(movies(&db).await.len(), 1, "items survive a missing disk");
}

#[tokio::test]
async fn unreadable_tracks_fall_back_to_ffprobe() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "Artist/Album/01 Track.flac", b"x");
    let db = Db::open_in_memory().await.unwrap();
    let lib = db
        .create_library(
            "Music",
            Some("music"),
            &[dir.path().to_str().unwrap().to_owned()],
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    let refresher = Refresher::new(db.clone(), Prober::new("ffprobe", 1));
    let report = refresher.refresh_library(lib.id).await.unwrap();
    assert_eq!(report.scan.added, 3, "artist, album and track: {report:?}");
    assert_eq!(report.music.tags_failed, 1);
    // ffprobe gets the file next, and neither retries until
    // the file changes.
    assert_eq!(
        report.probed + report.probe_failed,
        usize::from(have("ffprobe"))
    );
    let again = refresher.refresh_library(lib.id).await.unwrap();
    assert_eq!(again.music.tags_failed, 0);
    assert_eq!(again.probed + again.probe_failed, 0);

    let books = db
        .create_library("Books", Some("books"), &[], &serde_json::json!({}))
        .await
        .unwrap();
    let err = refresher.refresh_library(books.id).await.unwrap_err();
    assert!(matches!(err, RefreshError::Unsupported(_)), "{err}");
}

#[tokio::test]
async fn nfo_episode_numbers_and_locks_survive_rescans() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    write(r, "Show/Season 1/Show S01E01.mkv", b"x");
    // The NFO says this file is really episode 5.
    write(
        r,
        "Show/Season 1/Show S01E01.nfo",
        b"<episodedetails><title>Pilot</title><season>1</season><episode>5</episode></episodedetails>",
    );
    write(
        r,
        "Show/tvshow.nfo",
        b"<tvshow><title>Locked Show</title><lockdata>true</lockdata></tvshow>",
    );
    let db = Db::open_in_memory().await.unwrap();
    let lib = db
        .create_library(
            "TV",
            Some("tvshows"),
            &[r.to_str().unwrap().to_owned()],
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    let refresher = Refresher::new(db.clone(), Prober::new("ffprobe", 1));
    refresher.refresh_library(lib.id).await.unwrap();

    let episode = |db: Db| async move {
        db.query_items(&ItemQuery {
            recursive: true,
            include_kinds: vec![ItemKind::Episode],
            ..ItemQuery::default()
        })
        .await
        .unwrap()
        .0
        .remove(0)
    };
    assert_eq!(episode(db.clone()).await.index_number, Some(5));
    refresher.refresh_library(lib.id).await.unwrap();
    let e = episode(db.clone()).await;
    assert_eq!((e.name.as_str(), e.index_number), ("Pilot", Some(5)));

    // A locked series ignores later NFO edits.
    std::thread::sleep(Duration::from_millis(20));
    write(
        r,
        "Show/tvshow.nfo",
        b"<tvshow><title>Changed</title></tvshow>",
    );
    refresher.refresh_library(lib.id).await.unwrap();
    let series = db
        .query_items(&ItemQuery {
            recursive: true,
            include_kinds: vec![ItemKind::Series],
            ..ItemQuery::default()
        })
        .await
        .unwrap()
        .0;
    assert_eq!(series[0].name, "Locked Show");
}
