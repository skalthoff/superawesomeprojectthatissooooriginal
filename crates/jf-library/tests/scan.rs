//! Scanner behaviour on small folder trees laid out like real libraries.

use std::path::Path;

use jf_core::id::JfId;
use jf_core::item::{ItemKind, ScannedItem, VideoType};
use jf_library::{CollectionType, Library, item_id, scan};

fn touch(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"x").unwrap();
}

fn lib(root: &Path, t: CollectionType) -> Library {
    Library {
        id: JfId::new_random(),
        collection_type: t,
        paths: vec![root.to_str().unwrap().to_owned()],
    }
}

fn by_path<'a>(items: &'a [ScannedItem], root: &Path, rel: &str) -> &'a ScannedItem {
    let p = root.join(rel);
    let p = p.to_str().unwrap();
    items
        .iter()
        .find(|i| i.path.as_deref() == Some(p))
        .unwrap_or_else(|| panic!("no item at {rel}: {items:#?}"))
}

fn of_kind(items: &[ScannedItem], k: ItemKind) -> Vec<&ScannedItem> {
    items.iter().filter(|i| i.kind == k).collect()
}

#[test]
fn movie_folders() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    for f in [
        "Alien (1979)/Alien (1979).mkv",
        "Alien (1979)/Alien (1979)-trailer.mkv",
        "Alien (1979)/extras/Making Of.mkv",
        "Alien (1979)/poster.jpg",
        "Blade Runner (1982)/Blade Runner (1982) - 1080p.mkv",
        "Blade Runner (1982)/Blade Runner (1982) - 2160p.mkv",
        "Kill Bill (2003)/Kill Bill (2003) cd1.avi",
        "Kill Bill (2003)/Kill Bill (2003) cd2.avi",
        "Collection/Heat (1995).mkv",
        "Collection/Ronin (1998).mkv",
        "Loose (2010).mkv",
        "Disc (1999)/VIDEO_TS/VIDEO_TS.IFO",
        "Ignored/sample.mkv",
        ".hidden/Nope (2000).mkv",
    ] {
        touch(r, f);
    }
    let l = lib(r, CollectionType::Movies);
    let items = scan(&l).unwrap();

    let alien = by_path(&items, r, "Alien (1979)/Alien (1979).mkv");
    assert_eq!(alien.kind, ItemKind::Movie);
    assert_eq!(alien.name, "Alien");
    assert_eq!(alien.production_year, Some(1979));
    assert_eq!(alien.parent_id, Some(l.id));
    assert_eq!(alien.container.as_deref(), Some("mkv"));
    assert_eq!(alien.size, Some(1));
    assert_eq!(
        alien.id,
        item_id(ItemKind::Movie, alien.path.as_deref().unwrap())
    );

    let trailer = by_path(&items, r, "Alien (1979)/Alien (1979)-trailer.mkv");
    assert_eq!(trailer.kind, ItemKind::Trailer);
    assert_eq!(trailer.owner_id, Some(alien.id));
    assert_eq!(trailer.parent_id, None);
    assert_eq!(trailer.name, "Trailer");
    let making_of = by_path(&items, r, "Alien (1979)/extras/Making Of.mkv");
    assert_eq!(making_of.kind, ItemKind::Video);
    assert_eq!(making_of.extra_type, Some("Unknown"));
    assert_eq!(making_of.name, "Making Of");

    let br = by_path(
        &items,
        r,
        "Blade Runner (1982)/Blade Runner (1982) - 2160p.mkv",
    );
    let br_alt = by_path(
        &items,
        r,
        "Blade Runner (1982)/Blade Runner (1982) - 1080p.mkv",
    );
    assert_eq!(br.primary_version_id, None, "highest resolution is primary");
    assert_eq!(br_alt.primary_version_id, Some(br.id));
    assert_eq!(br.name, "Blade Runner");
    assert_eq!(br.production_year, Some(1982));

    let kb = by_path(&items, r, "Kill Bill (2003)/Kill Bill (2003) cd1.avi");
    assert_eq!(kb.additional_parts.len(), 1);
    assert!(kb.additional_parts[0].ends_with("cd2.avi"));
    assert_eq!(kb.name, "Kill Bill");

    let folder = by_path(&items, r, "Collection");
    assert_eq!(folder.kind, ItemKind::Folder);
    let heat = by_path(&items, r, "Collection/Heat (1995).mkv");
    assert_eq!(heat.parent_id, Some(folder.id));
    assert_eq!(heat.name, "Heat");

    let loose = by_path(&items, r, "Loose (2010).mkv");
    assert_eq!(loose.parent_id, Some(l.id));

    let disc = by_path(&items, r, "Disc (1999)");
    assert_eq!(disc.kind, ItemKind::Movie);
    assert_eq!(disc.video_type, Some(VideoType::Dvd));
    assert_eq!(disc.name, "Disc");

    assert_eq!(of_kind(&items, ItemKind::Movie).len(), 8, "{items:#?}");
    assert!(
        !items.iter().any(|i| i
            .path
            .as_deref()
            .is_some_and(|p| p.contains("Ignored") || p.contains(".hidden"))),
        "empty and hidden folders are dropped"
    );
}

#[test]
fn tv_shows() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    for f in [
        "Show (2020)/Season 01/Show S01E01.mkv",
        "Show (2020)/Season 01/Show S01E02-E03.mkv",
        "Show (2020)/Season 00/Show S00E01.mkv",
        "Show (2020)/Show S02E01.mkv",
        "Show (2020)/trailers/Teaser.mkv",
        "Show (2020)/tvshow.nfo",
        "Flat/Flat - 01.mkv",
        "Daily/Daily 2024-03-05.mkv",
        "Empty/notes.txt",
        "Extras/Season 1/Extras S01E01.mkv",
        "Other/Other S01E01.mkv",
    ] {
        touch(r, f);
    }
    let l = lib(r, CollectionType::TvShows);
    let items = scan(&l).unwrap();

    let show = by_path(&items, r, "Show (2020)");
    assert_eq!(show.kind, ItemKind::Series);
    assert_eq!(show.name, "Show");
    assert_eq!(show.production_year, Some(2020));
    assert_eq!(
        show.id,
        item_id(ItemKind::Series, show.path.as_deref().unwrap())
    );

    let s1 = by_path(&items, r, "Show (2020)/Season 01");
    assert_eq!(
        (s1.kind, s1.index_number, s1.name.as_str()),
        (ItemKind::Season, Some(1), "Season 1")
    );
    let s0 = by_path(&items, r, "Show (2020)/Season 00");
    assert_eq!(s0.name, "Specials");

    let e1 = by_path(&items, r, "Show (2020)/Season 01/Show S01E01.mkv");
    assert_eq!(e1.kind, ItemKind::Episode);
    assert_eq!(
        (e1.parent_index_number, e1.index_number),
        (Some(1), Some(1))
    );
    assert_eq!(e1.season_id, Some(s1.id));
    assert_eq!(e1.parent_id, Some(s1.id));
    assert_eq!(e1.series_id, Some(show.id));
    assert_eq!(e1.name, "Show S01E01");

    let e2 = by_path(&items, r, "Show (2020)/Season 01/Show S01E02-E03.mkv");
    assert_eq!((e2.index_number, e2.index_number_end), (Some(2), Some(3)));

    let s2e1 = by_path(&items, r, "Show (2020)/Show S02E01.mkv");
    let s2 = items
        .iter()
        .find(|i| i.id == s2e1.season_id.unwrap())
        .unwrap();
    assert!(s2.is_virtual);
    assert_eq!((s2.index_number, s2.name.as_str()), (Some(2), "Season 2"));
    let key = format!("{}2Season 2", show.id.0.hyphenated());
    assert_eq!(
        s2.id,
        JfId::for_item(ItemKind::Season.type_full_name(), &key, false)
    );

    let teaser = by_path(&items, r, "Show (2020)/trailers/Teaser.mkv");
    assert_eq!(teaser.owner_id, Some(show.id));
    assert_eq!(teaser.kind, ItemKind::Trailer);

    let flat = by_path(&items, r, "Flat/Flat - 01.mkv");
    assert_eq!(
        (flat.parent_index_number, flat.index_number),
        (Some(1), Some(1))
    );
    let flat_season = items.iter().find(|i| Some(i.id) == flat.season_id).unwrap();
    assert!(flat_season.is_virtual);

    let daily = by_path(&items, r, "Daily/Daily 2024-03-05.mkv");
    assert_eq!(
        daily.premiere_date,
        chrono::NaiveDate::from_ymd_opt(2024, 3, 5)
    );
    assert_eq!(daily.index_number, None);

    // Shows named like extras folders are still shows.
    assert_eq!(
        by_path(&items, r, "Extras/Season 1/Extras S01E01.mkv").kind,
        ItemKind::Episode
    );
    assert_eq!(
        by_path(&items, r, "Other/Other S01E01.mkv").kind,
        ItemKind::Episode
    );

    // A folder with no videos still lists as a series, as upstream does.
    assert_eq!(by_path(&items, r, "Empty").kind, ItemKind::Series);
}

#[test]
fn missing_or_empty_folders_refuse_to_scan() {
    let dir = tempfile::tempdir().unwrap();
    let l = lib(dir.path(), CollectionType::Movies);
    assert!(
        scan(&l).is_err(),
        "an empty folder looks like an unmounted disk"
    );
    let gone = lib(&dir.path().join("nope"), CollectionType::Movies);
    assert!(scan(&gone).is_err());
}

#[cfg(unix)]
#[test]
fn unreadable_subfolder_refuses_to_scan() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    touch(r, "Show/Season 1/Show S01E01.mkv");
    touch(r, "Other/Other S01E01.mkv");
    let season = r.join("Show/Season 1");
    std::fs::set_permissions(&season, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root ignores permissions; only check when the folder really is locked.
    let locked = std::fs::read_dir(&season).is_err();
    let result = scan(&lib(r, CollectionType::TvShows));
    std::fs::set_permissions(&season, std::fs::Permissions::from_mode(0o755)).unwrap();
    if locked {
        assert!(
            matches!(result, Err(jf_library::ScanError::ReadErrors(_))),
            "{result:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn unreadable_entry_refuses_to_scan() {
    let dir = tempfile::tempdir().unwrap();
    let r = dir.path();
    touch(r, "Heat (1995)/Heat (1995).mkv");
    // A symlink loop can't be read even by root.
    std::os::unix::fs::symlink("loop", r.join("Heat (1995)/loop")).unwrap();
    let result = scan(&lib(r, CollectionType::Movies));
    assert!(
        matches!(result, Err(jf_library::ScanError::ReadErrors(ref e)) if e.len() == 1),
        "{result:?}"
    );
}
