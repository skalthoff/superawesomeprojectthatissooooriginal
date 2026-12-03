//! Storing scans and reading the item tree back.

use std::path::Path;

use jf_core::item::ItemKind;
use jf_db::{Db, ItemQuery, ItemSort};
use jf_library::{CollectionType, Library, scan};

fn touch(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"x").unwrap();
}

#[tokio::test]
async fn scan_store_query_rescan() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    for f in [
        "Show/Season 1/Show S01E01.mkv",
        "Show/Season 1/Show S01E02.mkv",
        "Show/Season 2/Show S02E01.mkv",
        "Other/Other S01E01.mkv",
    ] {
        touch(r, f);
    }
    let root = r.to_str().unwrap().to_owned();
    let db = Db::open_in_memory().await.unwrap();
    let lib = db
        .create_library(
            "Shows",
            Some("tvshows"),
            std::slice::from_ref(&root),
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    assert_eq!(lib.id, jf_db::library_id_for_name("Shows"));
    assert!(
        db.create_library("shows", None, &[], &serde_json::json!({}))
            .await
            .is_err()
    );

    let l = Library {
        id: lib.id,
        collection_type: CollectionType::TvShows,
        paths: vec![root.clone()],
    };
    let stats = db.apply_scan(lib.id, &scan(&l).unwrap()).await.unwrap();
    assert_eq!(
        stats.added,
        2 + 2 + 1 + 4,
        "2 series, 3 seasons, 4 episodes: {stats:?}"
    );

    let (series, total) = db
        .query_items(&ItemQuery {
            parent_id: Some(lib.id),
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(total, 2);
    assert_eq!(series[0].name, "Other");
    let show = &series[1];
    assert_eq!(show.kind, ItemKind::Series);

    let (episodes, _) = db
        .query_items(&ItemQuery {
            parent_id: Some(show.id),
            recursive: true,
            include_kinds: vec![ItemKind::Episode],
            sort: vec![(ItemSort::IndexNumber, false)],
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    let order: Vec<_> = episodes
        .iter()
        .map(|e| (e.parent_index_number, e.index_number))
        .collect();
    assert_eq!(
        order,
        [(Some(1), Some(1)), (Some(1), Some(2)), (Some(2), Some(1))]
    );

    let (all, _) = db
        .query_items(&ItemQuery {
            parent_id: Some(lib.id),
            recursive: true,
            include_kinds: vec![ItemKind::Episode],
            limit: Some(2),
            start_index: 1,
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(all.len(), 2);

    let (found, _) = db
        .query_items(&ItemQuery {
            search_term: Some("s01e02".into()),
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(found.len(), 1);

    // A metadata name survives a rescan.
    let e1 = &episodes[0];
    sqlx_set_name(&db, e1.id, "Pilot").await;

    std::fs::remove_file(r.join("Show/Season 2/Show S02E01.mkv")).unwrap();
    std::fs::remove_dir(r.join("Show/Season 2")).unwrap();
    let stats = db.apply_scan(lib.id, &scan(&l).unwrap()).await.unwrap();
    assert_eq!(stats.removed, 2, "season 2 and its episode: {stats:?}");
    assert_eq!(db.item(e1.id).await.unwrap().unwrap().name, "Pilot");
}

async fn sqlx_set_name(db: &Db, id: jf_core::id::JfId, name: &str) {
    db.set_item_metadata_for_test(id, name).await.unwrap();
}

#[tokio::test]
async fn recursive_query_under_non_ascii_folder() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    touch(r, "Sammlung Über/Heat (1995).mkv");
    touch(r, "Sammlung Über/Ronin (1998).mkv");
    let root = r.to_str().unwrap().to_owned();
    let db = Db::open_in_memory().await.unwrap();
    let lib = db
        .create_library(
            "Filme",
            Some("movies"),
            std::slice::from_ref(&root),
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    let l = Library {
        id: lib.id,
        collection_type: CollectionType::Movies,
        paths: vec![root.clone()],
    };
    db.apply_scan(lib.id, &scan(&l).unwrap()).await.unwrap();
    let folder = db
        .item_by_path(r.join("Sammlung Über").to_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let (movies, _) = db
        .query_items(&ItemQuery {
            parent_id: Some(folder.id),
            recursive: true,
            include_kinds: vec![ItemKind::Movie],
            ..ItemQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(movies.len(), 2);
}

/// A folder that becomes an artist (new id at the same path) takes its
/// children with it when the old row goes; children whose own scan output
/// didn't change must still be written back.
#[tokio::test]
async fn folder_changing_kind_keeps_unchanged_children() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    touch(r, "Label/Sub/Singles/01 One.flac");
    let root = r.to_str().unwrap().to_owned();
    let db = Db::open_in_memory().await.unwrap();
    let lib = db
        .create_library(
            "Music",
            Some("music"),
            std::slice::from_ref(&root),
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    let l = Library {
        id: lib.id,
        collection_type: CollectionType::Music,
        paths: vec![root.clone()],
    };
    db.apply_scan(lib.id, &scan(&l).unwrap()).await.unwrap();
    let label = db
        .item_by_path(r.join("Label").to_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let album = r.join("Label/Sub/Singles");
    let album_before = db
        .item_by_path(album.to_str().unwrap())
        .await
        .unwrap()
        .unwrap();

    // artist.nfo makes Label an artist.
    touch(r, "Label/artist.nfo");
    db.apply_scan(lib.id, &scan(&l).unwrap()).await.unwrap();
    let label_after = db
        .item_by_path(r.join("Label").to_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(label.kind, ItemKind::Folder);
    assert_eq!(label_after.kind, ItemKind::MusicArtist);
    let album_after = db
        .item_by_path(album.to_str().unwrap())
        .await
        .unwrap()
        .expect("album survives its parent changing kind");
    assert_eq!(album_after.id, album_before.id);
    assert!(
        db.item_by_path(r.join("Label/Sub/Singles/01 One.flac").to_str().unwrap())
            .await
            .unwrap()
            .is_some()
    );
}

/// Playlist entries whose item id went away follow their file's path.
#[tokio::test]
async fn playlist_entries_relink_by_path() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    touch(r, "Band/Record/01 One.flac");
    let root = r.to_str().unwrap().to_owned();
    let db = Db::open_in_memory().await.unwrap();
    let lib = db
        .create_library(
            "Music",
            Some("music"),
            std::slice::from_ref(&root),
            &serde_json::json!({}),
        )
        .await
        .unwrap();
    let l = Library {
        id: lib.id,
        collection_type: CollectionType::Music,
        paths: vec![root],
    };
    db.apply_scan(lib.id, &scan(&l).unwrap()).await.unwrap();
    let path = r.join("Band/Record/01 One.flac");
    let track = db
        .item_by_path(path.to_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let pl = jf_core::id::JfId::new_random();
    db.create_playlist_with_id(&jf_db::NewPlaylist {
        id: pl,
        name: "Old".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let stale = jf_core::id::JfId::new_random();
    db.add_playlist_entries(
        pl,
        &[jf_db::NewPlaylistEntry {
            entry_id: stale,
            item_id: stale,
            item_path: Some(path.to_str().unwrap().to_owned()),
        }],
    )
    .await
    .unwrap();
    assert_eq!(db.relink_playlist_entries().await.unwrap(), 1);
    assert_eq!(db.playlist_entries(pl).await.unwrap(), [(stale, track.id)]);
    assert_eq!(db.relink_playlist_entries().await.unwrap(), 0);
}
