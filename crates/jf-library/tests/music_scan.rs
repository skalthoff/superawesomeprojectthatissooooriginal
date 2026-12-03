//! Music folder layouts into artists, albums, disc folders and tracks.

use std::path::Path;

use jf_core::id::JfId;
use jf_core::item::{ItemKind, ScannedItem};
use jf_library::{CollectionType, Library, item_id, scan};

fn touch(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"x").unwrap();
}

fn by_path<'a>(items: &'a [ScannedItem], root: &Path, rel: &str) -> &'a ScannedItem {
    let p = root.join(rel);
    let p = p.to_str().unwrap();
    items
        .iter()
        .find(|i| i.path.as_deref() == Some(p))
        .unwrap_or_else(|| panic!("no item at {rel}: {items:#?}"))
}

fn has_no_item(items: &[ScannedItem], root: &Path, rel: &str) -> bool {
    let p = root.join(rel);
    let p = p.to_str().unwrap();
    items.iter().all(|i| i.path.as_deref() != Some(p))
}

#[test]
fn artists_albums_discs_and_tracks() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    for f in [
        // Artist folder with albums.
        "Weezer/Pinkerton/01 Tired of Sex.flac",
        "Weezer/Pinkerton/02 Getchoo.flac",
        "Weezer/Pinkerton/folder.jpg",
        // Multi-disc album: no tracks at the top, only disc folders.
        "Weezer/Deluxe/CD1/01 One.mp3",
        "Weezer/Deluxe/Disc 2/01 Two.mp3",
        "Weezer/Deluxe/Scans/back.jpg",
        // Album straight in the library folder.
        "Loose Album/01 Song.m4a",
        // Artist recognised by its release-type subfolder.
        "Björk/Singles/Army of Me/01 Army of Me.ogg",
        // A folder of folders that isn't an artist: one album inside a
        // plain folder, next to a non-music folder.
        "Various/Compilations Box/x.txt",
        // Artist with an artist.nfo and a single loose track.
        "Solo/artist.nfo",
        "Solo/Track.opus",
        // Not music.
        "Docs/readme.txt",
        "Rips/album.cue",
        "stray.wav",
    ] {
        touch(r, f);
    }
    let lib = Library {
        id: JfId::new_random(),
        collection_type: CollectionType::Music,
        paths: vec![r.to_str().unwrap().to_owned()],
    };
    let items = scan(&lib).unwrap();

    let weezer = by_path(&items, r, "Weezer");
    assert_eq!(weezer.kind, ItemKind::MusicArtist);
    assert_eq!(weezer.parent_id, Some(lib.id));
    assert_eq!(
        weezer.id,
        item_id(ItemKind::MusicArtist, r.join("Weezer").to_str().unwrap())
    );

    let pinkerton = by_path(&items, r, "Weezer/Pinkerton");
    assert_eq!(pinkerton.kind, ItemKind::MusicAlbum);
    assert_eq!(pinkerton.parent_id, Some(weezer.id));
    let t1 = by_path(&items, r, "Weezer/Pinkerton/01 Tired of Sex.flac");
    assert_eq!(t1.kind, ItemKind::Audio);
    assert_eq!(t1.name, "01 Tired of Sex");
    assert_eq!(t1.container.as_deref(), Some("flac"));
    assert_eq!(t1.parent_id, Some(pinkerton.id));
    assert_eq!(t1.album_id, Some(pinkerton.id));
    assert_eq!(t1.size, Some(1));
    assert!(t1.file_modified_at.is_some());

    let deluxe = by_path(&items, r, "Weezer/Deluxe");
    assert_eq!(deluxe.kind, ItemKind::MusicAlbum);
    let cd1 = by_path(&items, r, "Weezer/Deluxe/CD1");
    assert_eq!(cd1.kind, ItemKind::Folder);
    assert_eq!(cd1.parent_id, Some(deluxe.id));
    let one = by_path(&items, r, "Weezer/Deluxe/CD1/01 One.mp3");
    assert_eq!(one.parent_id, Some(cd1.id));
    assert_eq!(one.album_id, Some(deluxe.id));
    let two = by_path(&items, r, "Weezer/Deluxe/Disc 2/01 Two.mp3");
    assert_eq!(two.album_id, Some(deluxe.id));
    // A folder without music inside an album is pruned.
    assert!(has_no_item(&items, r, "Weezer/Deluxe/Scans"));

    let loose = by_path(&items, r, "Loose Album");
    assert_eq!(loose.kind, ItemKind::MusicAlbum);
    assert_eq!(loose.parent_id, Some(lib.id));

    let bjork = by_path(&items, r, "Björk");
    assert_eq!(bjork.kind, ItemKind::MusicArtist);
    let singles = by_path(&items, r, "Björk/Singles");
    assert_eq!(singles.kind, ItemKind::Folder);
    let army = by_path(&items, r, "Björk/Singles/Army of Me");
    assert_eq!(army.kind, ItemKind::MusicAlbum);
    assert_eq!(army.parent_id, Some(singles.id));

    let solo = by_path(&items, r, "Solo");
    assert_eq!(solo.kind, ItemKind::MusicArtist);
    let track = by_path(&items, r, "Solo/Track.opus");
    assert_eq!(track.parent_id, Some(solo.id));
    assert_eq!(track.album_id, None);

    let stray = by_path(&items, r, "stray.wav");
    assert_eq!(stray.parent_id, Some(lib.id));

    for gone in ["Docs", "Rips", "Rips/album.cue", "Various"] {
        assert!(has_no_item(&items, r, gone), "{gone} should not be an item");
    }
}

#[test]
fn nested_artists_are_not_allowed() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    // "Label" holds artist folders: it is a plain folder, not an artist,
    // because its subfolders are artists rather than albums.
    touch(r, "Label/Artist A/Album 1/01.mp3");
    touch(r, "Label/Artist A/Album 2/01.mp3");
    let lib = Library {
        id: JfId::new_random(),
        collection_type: CollectionType::Music,
        paths: vec![r.to_str().unwrap().to_owned()],
    };
    let items = scan(&lib).unwrap();
    assert_eq!(by_path(&items, r, "Label").kind, ItemKind::Folder);
    let a = by_path(&items, r, "Label/Artist A");
    assert_eq!(a.kind, ItemKind::MusicArtist);
    assert_eq!(
        by_path(&items, r, "Label/Artist A/Album 1").kind,
        ItemKind::MusicAlbum
    );
}
