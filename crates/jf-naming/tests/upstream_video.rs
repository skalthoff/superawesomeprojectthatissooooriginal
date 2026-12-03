//! Upstream's VideoListResolver, MultiVersion and Stack tests, translated
//! from `tests/Jellyfin.Naming.Tests/Video` (generated, then hand-checked).
//! Upstream's 3D-format assertions are left out: 3D tagging isn't ported.

use jf_naming::stack::{self, FileStack};
use jf_naming::video::{self, ExtraType};
use jf_naming::video_list::{self, ListKind, VideoGroup};

/// (path, container, name, year, extra type).
type FileCase = (
    &'static str,
    &'static str,
    &'static str,
    Option<i32>,
    Option<ExtraType>,
);

fn list(files: &[&str], dirs: bool, tv: bool) -> Vec<VideoGroup> {
    let videos = files
        .iter()
        .filter_map(|f| {
            if dirs {
                video::resolve_directory(f, true, None)
            } else {
                video::resolve_file(f, None)
            }
        })
        .collect();
    let kind = if tv {
        ListKind::TvShows
    } else {
        ListKind::Movies
    };
    video_list::resolve(videos, true, true, None, kind)
}

fn test_stack_info(stack: &FileStack, name: &str, file_count: usize) {
    assert_eq!(stack.name, name);
    assert_eq!(stack.files.len(), file_count);
}

#[test]
fn multi_version_test_multi_edition1() {
    let files: &[&str] = &[
        "/movies/X-Men Days of Future Past/X-Men Days of Future Past - 1080p.mkv",
        "/movies/X-Men Days of Future Past/X-Men Days of Future Past-trailer.mp4",
        "/movies/X-Men Days of Future Past/X-Men Days of Future Past - [hsbs].mkv",
        "/movies/X-Men Days of Future Past/X-Men Days of Future Past [hsbs].mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.iter().filter(|v| v.extra_type.is_none()).count(), 1);
    assert_eq!(result.iter().filter(|v| v.extra_type.is_some()).count(), 1);
}

#[test]
fn multi_version_test_multi_edition2() {
    let files: &[&str] = &[
        "/movies/X-Men Days of Future Past/X-Men Days of Future Past - apple.mkv",
        "/movies/X-Men Days of Future Past/X-Men Days of Future Past-trailer.mp4",
        "/movies/X-Men Days of Future Past/X-Men Days of Future Past - banana.mkv",
        "/movies/X-Men Days of Future Past/X-Men Days of Future Past [banana].mp4",
    ];
    let result = list(files, false, false);
    assert_eq!(result.iter().filter(|v| v.extra_type.is_none()).count(), 1);
    assert_eq!(result.iter().filter(|v| v.extra_type.is_some()).count(), 1);
    assert_eq!(result[0].alternate_versions.len(), 2);
}

#[test]
fn multi_version_test_multi_edition3() {
    let files: &[&str] = &[
        "/movies/The Phantom of the Opera (1925)/The Phantom of the Opera (1925) - 1925 version.mkv",
        "/movies/The Phantom of the Opera (1925)/The Phantom of the Opera (1925) - 1929 version.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 1);
}

#[test]
fn multi_version_test_letter_folders() {
    let files: &[&str] = &[
        "/movies/M/Movie 1.mkv",
        "/movies/M/Movie 2.mkv",
        "/movies/M/Movie 3.mkv",
        "/movies/M/Movie 4.mkv",
        "/movies/M/Movie 5.mkv",
        "/movies/M/Movie 6.mkv",
        "/movies/M/Movie 7.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 7);
    assert!(result[0].alternate_versions.is_empty());
}

#[test]
fn multi_version_test_multi_version_limit() {
    let files: &[&str] = &[
        "/movies/Movie/Movie.mkv",
        "/movies/Movie/Movie-2.mkv",
        "/movies/Movie/Movie-3.mkv",
        "/movies/Movie/Movie-4.mkv",
        "/movies/Movie/Movie-5.mkv",
        "/movies/Movie/Movie-6.mkv",
        "/movies/Movie/Movie-7.mkv",
        "/movies/Movie/Movie-8.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 7);
}

#[test]
fn multi_version_test_multi_version_limit2() {
    let files: &[&str] = &[
        "/movies/Mo/Movie 1.mkv",
        "/movies/Mo/Movie 2.mkv",
        "/movies/Mo/Movie 3.mkv",
        "/movies/Mo/Movie 4.mkv",
        "/movies/Mo/Movie 5.mkv",
        "/movies/Mo/Movie 6.mkv",
        "/movies/Mo/Movie 7.mkv",
        "/movies/Mo/Movie 8.mkv",
        "/movies/Mo/Movie 9.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 9);
    assert!(result[0].alternate_versions.is_empty());
}

#[test]
fn multi_version_test_multi_version3() {
    let files: &[&str] = &[
        "/movies/Movie/Movie 1.mkv",
        "/movies/Movie/Movie 2.mkv",
        "/movies/Movie/Movie 3.mkv",
        "/movies/Movie/Movie 4.mkv",
        "/movies/Movie/Movie 5.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 5);
    assert!(result[0].alternate_versions.is_empty());
}

#[test]
fn multi_version_test_multi_version4() {
    let files: &[&str] = &[
        "/movies/Iron Man/Iron Man.mkv",
        "/movies/Iron Man/Iron Man (2008).mkv",
        "/movies/Iron Man/Iron Man (2009).mkv",
        "/movies/Iron Man/Iron Man (2010).mkv",
        "/movies/Iron Man/Iron Man (2011).mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 5);
    assert!(result[0].alternate_versions.is_empty());
}

#[test]
fn multi_version_test_multi_version5() {
    let files: &[&str] = &[
        "/movies/Iron Man/Iron Man.mkv",
        "/movies/Iron Man/Iron Man-720p.mkv",
        "/movies/Iron Man/Iron Man-test.mkv",
        "/movies/Iron Man/Iron Man-bluray.mkv",
        "/movies/Iron Man/Iron Man-3d.mkv",
        "/movies/Iron Man/Iron Man-3d-hsbs.mkv",
        "/movies/Iron Man/Iron Man[test].mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files[0].path, "/movies/Iron Man/Iron Man.mkv");
    assert_eq!(result[0].alternate_versions.len(), 6);
    assert_eq!(
        result[0].alternate_versions[0].files[0].path,
        "/movies/Iron Man/Iron Man-720p.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[1].files[0].path,
        "/movies/Iron Man/Iron Man-3d.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[2].files[0].path,
        "/movies/Iron Man/Iron Man-3d-hsbs.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[3].files[0].path,
        "/movies/Iron Man/Iron Man-bluray.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[4].files[0].path,
        "/movies/Iron Man/Iron Man-test.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[5].files[0].path,
        "/movies/Iron Man/Iron Man[test].mkv"
    );
}

#[test]
fn multi_version_test_multi_version6() {
    let files: &[&str] = &[
        "/movies/Iron Man/Iron Man.mkv",
        "/movies/Iron Man/Iron Man - 720p.mkv",
        "/movies/Iron Man/Iron Man - test.mkv",
        "/movies/Iron Man/Iron Man - bluray.mkv",
        "/movies/Iron Man/Iron Man - 3d.mkv",
        "/movies/Iron Man/Iron Man - 3d-hsbs.mkv",
        "/movies/Iron Man/Iron Man [test].mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files[0].path, "/movies/Iron Man/Iron Man.mkv");
    assert_eq!(result[0].alternate_versions.len(), 6);
    assert_eq!(
        result[0].alternate_versions[0].files[0].path,
        "/movies/Iron Man/Iron Man - 720p.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[1].files[0].path,
        "/movies/Iron Man/Iron Man - 3d.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[2].files[0].path,
        "/movies/Iron Man/Iron Man - 3d-hsbs.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[3].files[0].path,
        "/movies/Iron Man/Iron Man - bluray.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[4].files[0].path,
        "/movies/Iron Man/Iron Man - test.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[5].files[0].path,
        "/movies/Iron Man/Iron Man [test].mkv"
    );
}

#[test]
fn multi_version_test_multi_version7() {
    let files: &[&str] = &[
        "/movies/Iron Man/Iron Man - B (2006).mkv",
        "/movies/Iron Man/Iron Man - C (2007).mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
}

#[test]
fn multi_version_test_multi_version8() {
    let files: &[&str] = &[
        "/movies/Iron Man/Iron Man.mkv",
        "/movies/Iron Man/Iron Man_720p.mkv",
        "/movies/Iron Man/Iron Man_test.mkv",
        "/movies/Iron Man/Iron Man_bluray.mkv",
        "/movies/Iron Man/Iron Man_3d.mkv",
        "/movies/Iron Man/Iron Man_3d-hsbs.mkv",
        "/movies/Iron Man/Iron Man_3d.hsbs.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 6);
}

#[test]
fn multi_version_test_multi_version9() {
    let files: &[&str] = &[
        "/movies/Iron Man/Iron Man (2007).mkv",
        "/movies/Iron Man/Iron Man (2008).mkv",
        "/movies/Iron Man/Iron Man (2009).mkv",
        "/movies/Iron Man/Iron Man (2010).mkv",
        "/movies/Iron Man/Iron Man (2011).mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 5);
    assert!(result[0].alternate_versions.is_empty());
}

#[test]
fn multi_version_test_multi_version10() {
    let files: &[&str] = &[
        "/movies/Blade Runner (1982)/Blade Runner (1982) [Final Cut] [1080p HEVC AAC].mkv",
        "/movies/Blade Runner (1982)/Blade Runner (1982) [EE by ADM] [480p HEVC AAC,AAC,AAC].mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 1);
}

#[test]
fn multi_version_test_multi_version11() {
    let files: &[&str] = &[
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) [1080p] Blu-ray.x264.DTS.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) [2160p] Blu-ray.x265.AAC.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 1);
}

#[test]
fn multi_version_test_multi_version12() {
    let files: &[&str] = &[
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - Theatrical Release.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - Directors Cut.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 2160p.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 720p.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016).mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(
        result[0].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016).mkv"
    );
    assert_eq!(result[0].alternate_versions.len(), 5);
    assert_eq!(
        result[0].alternate_versions[0].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 2160p.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[1].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[2].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 720p.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[3].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - Directors Cut.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[4].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - Theatrical Release.mkv"
    );
}

#[test]
fn multi_version_test_multi_version13() {
    let files: &[&str] = &[
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - Theatrical Release.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - Directors Cut.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 2160p.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p Directors Cut.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 2160p Remux.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p Theatrical Release.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 720p.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p Remux.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 720p Directors Cut.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p High Bitrate.mkv",
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016).mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(
        result[0].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016).mkv"
    );
    assert_eq!(result[0].alternate_versions.len(), 11);
    assert_eq!(
        result[0].alternate_versions[0].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 2160p.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[1].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 2160p Remux.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[2].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[3].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p Directors Cut.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[4].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p High Bitrate.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[5].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p Remux.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[6].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 1080p Theatrical Release.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[7].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 720p.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[8].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - 720p Directors Cut.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[9].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - Directors Cut.mkv"
    );
    assert_eq!(
        result[0].alternate_versions[10].files[0].path,
        "/movies/X-Men Apocalypse (2016)/X-Men Apocalypse (2016) - Theatrical Release.mkv"
    );
}

#[test]
fn multi_version_resolve_given_folder_name_with_brackets_and_hyphens_groups_based_on_folder_name() {
    let files: &[&str] = &[
        "/movies/John Wick - Kapitel 3 (2019) [imdbid=tt6146586]/John Wick - Kapitel 3 (2019) [imdbid=tt6146586] - Version 1.mkv",
        "/movies/John Wick - Kapitel 3 (2019) [imdbid=tt6146586]/John Wick - Kapitel 3 (2019) [imdbid=tt6146586] - Version 2.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 1);
}

#[test]
fn multi_version_resolve_given_unclosed_brackets_does_not_group() {
    let files: &[&str] = &[
        "/movies/John Wick - Chapter 3 (2019)/John Wick - Chapter 3 (2019) [Version 1].mkv",
        "/movies/John Wick - Chapter 3 (2019)/John Wick - Chapter 3 (2019) [Version 2.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
}

#[test]
fn multi_version_test_empty_list() {
    let result = list(&[], false, false);
    assert!(result.is_empty());
}

#[test]
fn multi_version_resolve_given_underscore_separator_groups_versions() {
    let files: &[&str] = &[
        "/movies/Movie (2020)/Movie (2020)_4K.mkv",
        "/movies/Movie (2020)/Movie (2020)_1080p.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 1);
}

#[test]
fn multi_version_resolve_given_dot_separator_groups_versions() {
    let files: &[&str] = &[
        "/movies/Movie (2020)/Movie (2020).UHD.mkv",
        "/movies/Movie (2020)/Movie (2020).1080p.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 1);
}

#[test]
fn multi_version_test_multi_version_episode_in_own_folder() {
    let files: &[&str] = &[
        "/TV/Dexter/Dexter - S01E01/Dexter - S01E01 - 1080p.mkv",
        "/TV/Dexter/Dexter - S01E01/Dexter - S01E01 - 720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 1);
    assert!(
        result[0].files[0].path.contains("1080p"),
        "{}",
        result[0].files[0].path
    );
    assert!(
        result[0].alternate_versions[0].files[0]
            .path
            .contains("720p"),
        "{}",
        result[0].alternate_versions[0].files[0].path
    );
}

#[test]
fn multi_version_test_multi_version_episode_mixed_season_folder() {
    let files: &[&str] = &[
        "/TV/Dexter/Season 1/Dexter - S01E01 - 1080p.mkv",
        "/TV/Dexter/Season 1/Dexter - S01E01 - 720p.mkv",
        "/TV/Dexter/Season 1/Dexter - S01E02.mkv",
        "/TV/Dexter/Season 1/Dexter - S01E03 - 1080p.mkv",
        "/TV/Dexter/Season 1/Dexter - S01E03 - 720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 3);
    let e01 = result.iter().find(|r| r.files[0].path.contains("S01E01"));
    let e01 = e01.expect("found");
    assert_eq!(e01.alternate_versions.len(), 1);
    assert!(e01.files[0].path.contains("1080p"), "{}", e01.files[0].path);
    let e02 = result.iter().find(|r| r.files[0].path.contains("S01E02"));
    let e02 = e02.expect("found");
    assert!(e02.alternate_versions.is_empty());
    let e03 = result.iter().find(|r| r.files[0].path.contains("S01E03"));
    let e03 = e03.expect("found");
    assert_eq!(e03.alternate_versions.len(), 1);
}

#[test]
fn multi_version_test_multi_version_episode_dont_collapse() {
    let files: &[&str] = &[
        "/TV/Dexter/Season 1/Dexter - S01E01.mkv",
        "/TV/Dexter/Season 1/Dexter - S01E02.mkv",
        "/TV/Dexter/Season 1/Dexter - S01E03.mkv",
        "/TV/Dexter/Season 1/Dexter - S01E04.mkv",
        "/TV/Dexter/Season 1/Dexter - S01E05.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 5);
    assert!(result.iter().all(|r| r.alternate_versions.is_empty()));
}

#[test]
fn multi_version_test_multi_version_episode_with_version_suffix() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - Aired.mkv",
        "/TV/Show/Season 1/Show - S01E01 - Uncensored.mkv",
        "/TV/Show/Season 1/Show - S01E02 - Aired.mkv",
        "/TV/Show/Season 1/Show - S01E02 - Uncensored.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 2);
    assert!(result.iter().all(|r| r.alternate_versions.len() == 1));
}

#[test]
fn multi_version_test_multi_version_episode_four_versions() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - VersionA.mkv",
        "/TV/Show/Season 1/Show - S01E01 - VersionB.mkv",
        "/TV/Show/Season 1/Show - S01E01 - VersionC.mkv",
        "/TV/Show/Season 1/Show - S01E01 - VersionD.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 3);
}

#[test]
fn multi_version_test_multi_version_episode_with_resolutions() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - 720p.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 2160p.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 1080p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 2);
    assert!(
        result[0].files[0].path.contains("2160p"),
        "{}",
        result[0].files[0].path
    );
    assert!(
        result[0].alternate_versions[0].files[0]
            .path
            .contains("1080p"),
        "{}",
        result[0].alternate_versions[0].files[0].path
    );
    assert!(
        result[0].alternate_versions[1].files[0]
            .path
            .contains("720p"),
        "{}",
        result[0].alternate_versions[1].files[0].path
    );
}

#[test]
fn multi_version_test_multi_version_episode_different_seasons() {
    let files: &[&str] = &["/TV/Show/Show - S01E01.mkv", "/TV/Show/Show - S02E01.mkv"];
    let result = list(files, false, true);
    assert_eq!(result.len(), 2);
    assert!(result.iter().all(|r| r.alternate_versions.is_empty()));
}

#[test]
fn multi_version_test_multi_version_episode_disabled_by_default() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - 1080p.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 720p.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
}

#[test]
fn multi_version_test_multi_version_episode_same_number_different_title() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - Pilot.mkv",
        "/TV/Show/Season 1/Show - S01E01 - Completely Different Title.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 1);
}

#[test]
fn multi_version_test_multi_version_episode_with_title() {
    let files: &[&str] = &[
        "/TV/Show/Show - S01E01/Show - S01E01 - Episode Title - 1080p.mkv",
        "/TV/Show/Show - S01E01/Show - S01E01 - Episode Title - 720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 1);
    assert!(
        result[0].files[0].path.contains("1080p"),
        "{}",
        result[0].files[0].path
    );
    assert!(
        result[0].alternate_versions[0].files[0]
            .path
            .contains("720p"),
        "{}",
        result[0].alternate_versions[0].files[0].path
    );
}

#[test]
fn multi_version_test_multi_version_episode_with_title_mixed_folder() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - Pilot - 1080p.mkv",
        "/TV/Show/Season 1/Show - S01E01 - Pilot - 720p.mkv",
        "/TV/Show/Season 1/Show - S01E02 - Second Episode - 1080p.mkv",
        "/TV/Show/Season 1/Show - S01E02 - Second Episode - 720p.mkv",
        "/TV/Show/Season 1/Show - S01E03 - Third Episode.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 3);
    let e01 = result.iter().find(|r| r.files[0].path.contains("S01E01"));
    let e01 = e01.expect("found");
    assert_eq!(e01.alternate_versions.len(), 1);
    let e02 = result.iter().find(|r| r.files[0].path.contains("S01E02"));
    let e02 = e02.expect("found");
    assert_eq!(e02.alternate_versions.len(), 1);
    let e03 = result.iter().find(|r| r.files[0].path.contains("S01E03"));
    let e03 = e03.expect("found");
    assert!(e03.alternate_versions.is_empty());
}

#[test]
fn multi_version_test_multi_version_episode_in_season_subfolder() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01/Show - S01E01 - 1080p.mkv",
        "/TV/Show/Season 1/Show - S01E01/Show - S01E01 - 720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].alternate_versions.len(), 1);
    assert!(
        result[0].files[0].path.contains("1080p"),
        "{}",
        result[0].files[0].path
    );
    assert!(
        result[0].alternate_versions[0].files[0]
            .path
            .contains("720p"),
        "{}",
        result[0].alternate_versions[0].files[0].path
    );
}

#[test]
fn multi_version_test_multi_version_episode_with_title_and_version_suffix() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - Pilot - Aired.mkv",
        "/TV/Show/Season 1/Show - S01E01 - Pilot - Uncensored.mkv",
        "/TV/Show/Season 1/Show - S01E02 - The Getaway - Aired.mkv",
        "/TV/Show/Season 1/Show - S01E02 - The Getaway - Uncensored.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 2);
    assert!(result.iter().all(|r| r.alternate_versions.len() == 1));
}

#[test]
fn multi_version_test_multi_version_episode_with_additional_parts_cd() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - 1080p cd1.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 1080p cd2.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
    assert_eq!(result[0].alternate_versions.len(), 1);
    assert!(
        result[0].alternate_versions[0].files[0]
            .path
            .contains("720p"),
        "{}",
        result[0].alternate_versions[0].files[0].path
    );
}

#[test]
fn multi_version_test_multi_version_episode_with_additional_parts_dash_part() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - 1080p - part1.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 1080p - part2.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
    assert_eq!(result[0].alternate_versions.len(), 1);
    assert!(
        result[0].alternate_versions[0].files[0]
            .path
            .contains("720p"),
        "{}",
        result[0].alternate_versions[0].files[0].path
    );
}

#[test]
fn multi_version_test_multi_version_episode_with_additional_parts_pt() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - 1080p.pt1.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 1080p.pt2.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
    assert_eq!(result[0].alternate_versions.len(), 1);
    assert!(
        result[0].alternate_versions[0].files[0]
            .path
            .contains("720p"),
        "{}",
        result[0].alternate_versions[0].files[0].path
    );
}

#[test]
fn multi_version_test_multi_version_episode_with_additional_parts_and_title() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - Pilot - 1080p part1.mkv",
        "/TV/Show/Season 1/Show - S01E01 - Pilot - 1080p part2.mkv",
        "/TV/Show/Season 1/Show - S01E01 - Pilot - 720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
    assert_eq!(result[0].alternate_versions.len(), 1);
    assert!(
        result[0].alternate_versions[0].files[0]
            .path
            .contains("720p"),
        "{}",
        result[0].alternate_versions[0].files[0].path
    );
}

#[test]
fn multi_version_test_multi_version_episode_with_additional_parts_and_title_dash_separator() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - Pilot - 1080p - part1.mkv",
        "/TV/Show/Season 1/Show - S01E01 - Pilot - 1080p - part2.mkv",
        "/TV/Show/Season 1/Show - S01E01 - Pilot - 720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
    assert_eq!(result[0].alternate_versions.len(), 1);
    assert!(
        result[0].alternate_versions[0].files[0]
            .path
            .contains("720p"),
        "{}",
        result[0].alternate_versions[0].files[0].path
    );
}

#[test]
fn multi_version_test_multi_version_episode_with_additional_parts_and_multiple_episodes() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - 1080p cd1.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 1080p cd2.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 720p.mkv",
        "/TV/Show/Season 1/Show - S01E02 - Other.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 2);
    let e01 = result.iter().find(|r| r.files[0].path.contains("S01E01"));
    let e01 = e01.expect("found");
    assert_eq!(e01.files.len(), 2);
    assert_eq!(e01.alternate_versions.len(), 1);
    let e02 = result.iter().find(|r| r.files[0].path.contains("S01E02"));
    let e02 = e02.expect("found");
    assert!(e02.alternate_versions.is_empty());
}

#[test]
fn multi_version_test_multi_version_episode_part_stack_alongside_single_file_resolutions() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/S01E01 - 720p.mkv",
        "/TV/Show/Season 1/S01E01 - 1080p.mkv",
        "/TV/Show/Season 1/S01E01 - Part 1.mkv",
        "/TV/Show/Season 1/S01E01 - Part 2.mkv",
        "/TV/Show/Season 1/S01E01 - Part 3.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 3);
    assert!(result[0].files.iter().all(|f| f.path.contains("Part")));
    assert_eq!(result[0].alternate_versions.len(), 2);
    assert!(
        result[0]
            .alternate_versions
            .iter()
            .any(|f| f.files[0].path.contains("1080p"))
    );
    assert!(
        result[0]
            .alternate_versions
            .iter()
            .any(|f| f.files[0].path.contains("720p"))
    );
}

#[test]
fn multi_version_test_multi_version_episode_two_part_stacks() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - 1080p - part1.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 1080p - part2.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 720p - part1.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 720p - part2.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
    assert!(
        result[0].files[0].path.contains("1080p"),
        "{}",
        result[0].files[0].path
    );
    assert_eq!(result[0].alternate_versions.len(), 1);
    let alt = &result[0].alternate_versions[0];
    assert_eq!(alt.files.len(), 2);
    assert!(alt.files.iter().all(|f| f.path.contains("720p")));
}

#[test]
fn multi_version_test_multi_version_episode_part_stack_with_trailer() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - 1080p part1.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 1080p part2.mkv",
        "/TV/Show/Season 1/Show - S01E01 - 720p.mkv",
        "/TV/Show/Season 1/Show - S01E01-trailer.mp4",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 2);
    let episode = result.iter().find(|r| r.extra_type.is_none());
    let episode = episode.expect("found");
    assert_eq!(episode.files.len(), 2);
    assert_eq!(episode.alternate_versions.len(), 1);
    assert!(
        episode.alternate_versions[0].files[0].path.contains("720p"),
        "{}",
        episode.alternate_versions[0].files[0].path
    );
    let trailer = result.iter().find(|r| r.extra_type.is_some());
    let trailer = trailer.expect("found");
    assert_eq!(trailer.extra_type, Some(ExtraType::Trailer));
}

#[test]
fn multi_version_test_movie_stacking_with_part_naming() {
    let files: &[&str] = &[
        "/movies/Movie/Movie part1.mkv",
        "/movies/Movie/Movie part2.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
}

#[test]
fn multi_version_test_movie_stacking_with_dash_part_naming() {
    let files: &[&str] = &[
        "/movies/Movie/Movie - part1.mkv",
        "/movies/Movie/Movie - part2.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
}

#[test]
fn multi_version_test_movie_stacking_with_pt_naming() {
    let files: &[&str] = &["/movies/Movie/Movie.pt1.mkv", "/movies/Movie/Movie.pt2.mkv"];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
}

#[test]
fn multi_version_test_movie_stacking_with_hyphen_no_spaces() {
    let files: &[&str] = &[
        "/movies/Movie/Movie-part1.mkv",
        "/movies/Movie/Movie-part2.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
}

#[test]
fn multi_version_test_movie_stacking_with_hyphen_no_spaces_and_version() {
    let files: &[&str] = &[
        "/movies/Movie/Movie-1080p-part1.mkv",
        "/movies/Movie/Movie-1080p-part2.mkv",
        "/movies/Movie/Movie-720p.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
    assert_eq!(result[0].alternate_versions.len(), 1);
}

#[test]
fn multi_version_test_movie_multi_version_with_stacked_alternate() {
    let files: &[&str] = &[
        "/movies/Inception (2010)/Inception (2010).mkv",
        "/movies/Inception (2010)/Inception (2010) - 4k part1.mkv",
        "/movies/Inception (2010)/Inception (2010) - 4k part2.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 1);
    assert_eq!(
        result[0].files[0].path,
        "/movies/Inception (2010)/Inception (2010).mkv"
    );
    assert_eq!(result[0].alternate_versions.len(), 1);
    let stacked_alternate = &result[0].alternate_versions[0];
    assert_eq!(stacked_alternate.files.len(), 2);
    assert!(
        stacked_alternate
            .files
            .iter()
            .all(|f| f.path.contains("4k part"))
    );
}

#[test]
fn multi_version_test_episode_stacking_with_hyphen_no_spaces() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01-1080p-cd1.mkv",
        "/TV/Show/Season 1/Show - S01E01-1080p-cd2.mkv",
        "/TV/Show/Season 1/Show - S01E01-720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
    assert_eq!(result[0].alternate_versions.len(), 1);
}

#[test]
fn multi_version_test_episode_stacking_with_hyphen_no_spaces_and_title() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show - S01E01 - Pilot-1080p-part1.mkv",
        "/TV/Show/Season 1/Show - S01E01 - Pilot-1080p-part2.mkv",
        "/TV/Show/Season 1/Show - S01E01 - Pilot-720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
    assert_eq!(result[0].alternate_versions.len(), 1);
}

#[test]
fn multi_version_test_multi_version_episode_absolute_numbering_with_number_in_series_title() {
    let files: &[&str] = &[
        "/anime/IS Infinite Stratos 2/IS Infinite Stratos 2 - 01 - The Memory of a Summer (b6f40849).mkv",
        "/anime/IS Infinite Stratos 2/IS Infinite Stratos 2 - 02 - Heart Pain Killer (d8c0896c).mkv",
        "/anime/IS Infinite Stratos 2/IS Infinite Stratos 2 - 03 - Translucent Chord (4ecce3dd).mkv",
        "/anime/IS Infinite Stratos 2/IS Infinite Stratos 2 - 04 - The Mysterious Lady (837a1909).mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 4);
    assert!(result.iter().all(|r| r.alternate_versions.is_empty()));
}

#[test]
fn multi_version_test_multi_version_episode_absolute_numbering_dont_collapse() {
    let files: &[&str] = &[
        "/anime/Bleach/Bleach - 001 - The Day I Became a Shinigami.mkv",
        "/anime/Bleach/Bleach - 002 - The Shinigami's Work.mkv",
        "/anime/Bleach/Bleach - 003 - The Older Brother's Wish.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 3);
    assert!(result.iter().all(|r| r.alternate_versions.is_empty()));
}

#[test]
fn video_list_test_stack_and_extras() {
    let files: &[&str] = &[
        "Harry Potter and the Deathly Hallows-trailer.mkv",
        "Harry Potter and the Deathly Hallows.trailer.mkv",
        "Harry Potter and the Deathly Hallows part1.mkv",
        "Harry Potter and the Deathly Hallows part2.mkv",
        "Harry Potter and the Deathly Hallows part3.mkv",
        "Harry Potter and the Deathly Hallows part4.mkv",
        "Batman-deleted.mkv",
        "Batman-sample.mkv",
        "Batman-trailer.mkv",
        "Batman part1.mkv",
        "Batman part2.mkv",
        "Batman part3.mkv",
        "Avengers.mkv",
        "Avengers-trailer.mkv",
        "trailer.mkv",
        "WillyWonka-trailer.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 11);
    let batman = result.iter().find(|x| x.name == "Batman");
    let batman = batman.expect("found");
    assert_eq!(batman.files.len(), 3);
    let harry = result
        .iter()
        .find(|x| x.name == "Harry Potter and the Deathly Hallows");
    let harry = harry.expect("found");
    assert_eq!(harry.files.len(), 4);
    assert!(result[2].extra_type.is_none());
    assert_eq!(result[3].extra_type, Some(ExtraType::Trailer));
    assert_eq!(result[4].extra_type, Some(ExtraType::Trailer));
    assert_eq!(result[5].extra_type, Some(ExtraType::DeletedScene));
    assert_eq!(result[6].extra_type, Some(ExtraType::Sample));
    assert_eq!(result[7].extra_type, Some(ExtraType::Trailer));
    assert_eq!(result[8].extra_type, Some(ExtraType::Trailer));
    assert_eq!(result[9].extra_type, Some(ExtraType::Trailer));
    assert_eq!(result[10].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_test_with_metadata() {
    let files: &[&str] = &["300.mkv", "300.nfo"];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
}

#[test]
fn video_list_test_with_extra() {
    let files: &[&str] = &["300.mkv", "300 - trailer.mkv"];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
    assert!(result[0].extra_type.is_none());
    assert_eq!(result[1].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_test_variation_with_folder_name() {
    let files: &[&str] = &[
        "X-Men Days of Future Past - 1080p.mkv",
        "X-Men Days of Future Past-trailer.mp4",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
    assert!(result[0].extra_type.is_none());
    assert_eq!(result[1].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_test_trailer2() {
    let files: &[&str] = &[
        "X-Men Days of Future Past - 1080p.mkv",
        "X-Men Days of Future Past-trailer.mp4",
        "X-Men Days of Future Past-trailer2.mp4",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 3);
    assert!(result[0].extra_type.is_none());
    assert_eq!(result[1].extra_type, Some(ExtraType::Trailer));
    assert_eq!(result[2].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_resolve_same_name_and_year_returns_single_item() {
    let files: &[&str] = &[
        "Looper (2012)-trailer.mkv",
        "Looper 2012-trailer.mkv",
        "Looper.2012.bluray.720p.x264.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 3);
    assert!(result[0].extra_type.is_none());
    assert_eq!(result[1].extra_type, Some(ExtraType::Trailer));
    assert_eq!(result[2].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_resolve_trailer_matches_folder_name_returns_single_item() {
    let files: &[&str] = &[
        "/movies/Looper (2012)/Looper (2012)-trailer.mkv",
        "/movies/Looper (2012)/Looper.bluray.720p.x264.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
    assert!(result[0].extra_type.is_none());
    assert_eq!(result[1].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_test_separate_files() {
    let files: &[&str] = &[
        "My video 1.mkv",
        "My video 2.mkv",
        "My video 3.mkv",
        "My video 4.mkv",
        "My video 5.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 5);
}

#[test]
fn video_list_test_multi_disc() {
    let files: &[&str] = &[
        "M:/Movies (DVD)/Movies (Musical)/Sound of Music (1965)/Sound of Music Disc 1",
        "M:/Movies (DVD)/Movies (Musical)/Sound of Music (1965)/Sound of Music Disc 2",
    ];
    let result = list(files, true, false);
    assert_eq!(result.len(), 1);
}

#[test]
fn video_list_test_pound_sign() {
    let files: &[&str] = &["My movie #1.mp4", "My movie #2.mp4"];
    let result = list(files, true, false);
    assert_eq!(result.len(), 2);
}

#[test]
fn video_list_test_stacked_with_trailer() {
    let files: &[&str] = &[
        "No (2012) part1.mp4",
        "No (2012) part2.mp4",
        "No (2012) part1-trailer.mp4",
        "No (2012)-trailer.mp4",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 3);
    assert!(result[0].extra_type.is_none());
    assert_eq!(result[1].extra_type, Some(ExtraType::Trailer));
    assert_eq!(result[2].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_test_extras_by_folder_name() {
    let files: &[&str] = &[
        "/Movies/Top Gun (1984)/movie.mp4",
        "/Movies/Top Gun (1984)/Top Gun (1984)-trailer.mp4",
        "/Movies/Top Gun (1984)/Top Gun (1984)-trailer2.mp4",
        "/Movies/trailer.mp4",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 4);
    assert!(result[0].extra_type.is_none());
    assert_eq!(result[1].extra_type, Some(ExtraType::Trailer));
    assert_eq!(result[2].extra_type, Some(ExtraType::Trailer));
    assert_eq!(result[3].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_test_double_tags() {
    let files: &[&str] = &[
        "/MCFAMILY-PC/Private3$/Heterosexual/Breast In Class 2 Counterfeit Racks (2011)/Breast In Class 2 Counterfeit Racks (2011) Disc 1 cd1.avi",
        "/MCFAMILY-PC/Private3$/Heterosexual/Breast In Class 2 Counterfeit Racks (2011)/Breast In Class 2 Counterfeit Racks (2011) Disc 1 cd2.avi",
        "/MCFAMILY-PC/Private3$/Heterosexual/Breast In Class 2 Counterfeit Racks (2011)/Breast In Class 2 Disc 2 cd1.avi",
        "/MCFAMILY-PC/Private3$/Heterosexual/Breast In Class 2 Counterfeit Racks (2011)/Breast In Class 2 Disc 2 cd2.avi",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
}

#[test]
fn video_list_test_argument_out_of_range_exception() {
    let files: &[&str] =
        &["/nas-markrobbo78/Videos/INDEX HTPC/Movies/Watched/3 - ACTION/Argo (2012)/movie.mkv"];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
}

#[test]
fn video_list_test_colony() {
    let files: &[&str] = &["The Colony.mkv"];
    let result = list(files, false, false);
    assert_eq!(result.len(), 1);
}

#[test]
fn video_list_test_four_sisters() {
    let files: &[&str] = &[
        "Four Sisters and a Wedding - A.avi",
        "Four Sisters and a Wedding - B.avi",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
}

#[test]
fn video_list_test_four_rooms() {
    let files: &[&str] = &["Four Rooms - A.avi", "Four Rooms - A.mp4"];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
}

#[test]
fn video_list_test_movie_trailer() {
    let files: &[&str] = &[
        "/Server/Despicable Me/Despicable Me (2010).mkv",
        "/Server/Despicable Me/trailer.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
    assert!(result[0].extra_type.is_none());
    assert_eq!(result[1].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_resolve_trailer_in_trailers_folder_returns_correct_extra_type() {
    let files: &[&str] = &[
        "/Server/Despicable Me/Despicable Me (2010).mkv",
        "/Server/Despicable Me/trailers/some title.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
    assert!(result[0].extra_type.is_none());
    assert_eq!(result[1].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_test_subfolders() {
    let files: &[&str] = &[
        "/Movies/Despicable Me/Despicable Me.mkv",
        "/Movies/Despicable Me/trailers/trailer.mkv",
    ];
    let result = list(files, false, false);
    assert_eq!(result.len(), 2);
    assert!(result[0].extra_type.is_none());
    assert_eq!(result[1].extra_type, Some(ExtraType::Trailer));
}

#[test]
fn video_list_test_directory_stack() {
    let stack = FileStack {
        name: String::new(),
        is_directory: false,
        files: Vec::new(),
    };
    assert!(!stack.contains_file("XX", true));
}

#[test]
fn stack_test_simple_stack() {
    let files: &[&str] = &[
        "Bad Boys (2006) part1.mkv",
        "Bad Boys (2006) part2.mkv",
        "Bad Boys (2006) part3.mkv",
        "Bad Boys (2006) part4.mkv",
        "Bad Boys (2006)-trailer.mkv",
    ];
    let result = stack::resolve_files(files);
    assert_eq!(result.len(), 1);
    test_stack_info(&result[0], "Bad Boys (2006)", 4);
}

#[test]
fn stack_test_false_positives() {
    let files: &[&str] = &["Bad Boys (2006).mkv", "Bad Boys (2007).mkv"];
    let result = stack::resolve_files(files);
    assert!(result.is_empty());
}

#[test]
fn stack_test_false_positives2() {
    let files: &[&str] = &["Bad Boys 2006.mkv", "Bad Boys 2007.mkv"];
    let result = stack::resolve_files(files);
    assert!(result.is_empty());
}

#[test]
fn stack_test_false_positives3() {
    let files: &[&str] = &["300 (2006).mkv", "300 (2007).mkv"];
    let result = stack::resolve_files(files);
    assert!(result.is_empty());
}

#[test]
fn stack_test_false_positives4() {
    let files: &[&str] = &["300 2006.mkv", "300 2007.mkv"];
    let result = stack::resolve_files(files);
    assert!(result.is_empty());
}

#[test]
fn stack_test_false_positives5() {
    let files: &[&str] = &[
        "Star Trek 1 - The motion picture.mkv",
        "Star Trek 2- The wrath of khan.mkv",
    ];
    let result = stack::resolve_files(files);
    assert!(result.is_empty());
}

#[test]
fn stack_test_false_positives6() {
    let files: &[&str] = &[
        "Red Riding in the Year of Our Lord 1983 (2009).mkv",
        "Red Riding in the Year of Our Lord 1980 (2009).mkv",
        "Red Riding in the Year of Our Lord 1974 (2009).mkv",
    ];
    let result = stack::resolve_files(files);
    assert!(result.is_empty());
}

#[test]
fn stack_test_stack_name() {
    let files: &[&str] = &[
        "d:/movies/300 2006 part1.mkv",
        "d:/movies/300 2006 part2.mkv",
    ];
    let result = stack::resolve_files(files);
    assert_eq!(result.len(), 1);
    test_stack_info(&result[0], "300 2006", 2);
}

#[test]
fn stack_resolve_files_given_part_in_middle_of_name_returns_no_stack() {
    let files: &[&str] = &[
        "Bad Boys (2006).part1.stv.unrated.multi.1080p.bluray.x264-rough.mkv",
        "Bad Boys (2006).part2.stv.unrated.multi.1080p.bluray.x264-rough.mkv",
        "Bad Boys (2006).part3.stv.unrated.multi.1080p.bluray.x264-rough.mkv",
        "Bad Boys (2006).part4.stv.unrated.multi.1080p.bluray.x264-rough.mkv",
        "Bad Boys (2006)-trailer.mkv",
    ];
    let result = stack::resolve_files(files);
    assert!(result.is_empty());
}

#[test]
fn stack_resolve_files_file_names_with_missing_part_type_returns_no_stack() {
    let files: &[&str] = &[
        "Bad Boys (2006).mkv",
        "Bad Boys (2006) 1.mkv",
        "Bad Boys (2006) 2.mkv",
        "Bad Boys (2006) 3.mkv",
        "Bad Boys (2006)-trailer.mkv",
    ];
    let result = stack::resolve_files(files);
    assert!(result.is_empty());
}

#[test]
fn stack_test_simple_stack_with_numeric_name() {
    let files: &[&str] = &[
        "300 (2006) part1.mkv",
        "300 (2006) part2.mkv",
        "300 (2006) part3.mkv",
        "300 (2006) part4.mkv",
        "300 (2006)-trailer.mkv",
    ];
    let result = stack::resolve_files(files);
    assert_eq!(result.len(), 1);
    test_stack_info(&result[0], "300 (2006)", 4);
}

#[test]
fn stack_test_mixed_expressions_not_allowed() {
    let files: &[&str] = &[
        "Bad Boys (2006) part1.mkv",
        "Bad Boys (2006) part2.mkv",
        "Bad Boys (2006) part3.mkv",
        "Bad Boys (2006) parta.mkv",
        "Bad Boys (2006)-trailer.mkv",
    ];
    let result = stack::resolve_files(files);
    assert_eq!(result.len(), 1);
    test_stack_info(&result[0], "Bad Boys (2006)", 3);
}

#[test]
fn stack_test_dual_stacks() {
    let files: &[&str] = &[
        "Bad Boys (2006) part1.mkv",
        "Bad Boys (2006) part2.mkv",
        "Bad Boys (2006) part3.mkv",
        "Bad Boys (2006) part4.mkv",
        "Bad Boys (2006)-trailer.mkv",
        "300 (2006) part1.mkv",
        "300 (2006) part2.mkv",
        "300 (2006) part3.mkv",
        "300 (2006)-trailer.mkv",
    ];
    let result = stack::resolve_files(files);
    assert_eq!(result.len(), 2);
    test_stack_info(&result[1], "Bad Boys (2006)", 4);
    test_stack_info(&result[0], "300 (2006)", 3);
}

#[test]
fn stack_test_directories() {
    let files: &[&str] = &["blah blah - cd 1", "blah blah - cd 2"];
    let result = stack::resolve_directories(files);
    assert_eq!(result.len(), 1);
    test_stack_info(&result[0], "blah blah", 2);
}

#[test]
fn stack_test_missing_parttype() {
    let files: &[&str] = &["300a.mkv", "300b.mkv", "300c.mkv", "300-trailer.mkv"];
    let result = stack::resolve_files(files);
    assert!(result.is_empty());
}

#[test]
fn stack_test_fail_sequence() {
    let files: &[&str] = &[
        "300 part1.mkv",
        "300 part2.mkv",
        "Avatar",
        "Avengers part1.mkv",
        "Avengers part2.mkv",
        "Avengers part3.mkv",
    ];
    let result = stack::resolve_files(files);
    assert_eq!(result.len(), 2);
    test_stack_info(&result[0], "300", 2);
    test_stack_info(&result[1], "Avengers", 3);
}

#[test]
fn stack_test_mixed_expressions() {
    let files: &[&str] = &[
        "Bad Boys (2006) part1.mkv",
        "Bad Boys (2006) part2.mkv",
        "Bad Boys (2006) part3.mkv",
        "Bad Boys (2006) part4.mkv",
        "Bad Boys (2006)-trailer.mkv",
        "300 (2006) parta.mkv",
        "300 (2006) partb.mkv",
        "300 (2006) partc.mkv",
        "300 (2006) partd.mkv",
        "300 (2006)-trailer.mkv",
        "300a.mkv",
        "300b.mkv",
        "300c.mkv",
        "300-trailer.mkv",
    ];
    let result = stack::resolve_files(files);
    assert_eq!(result.len(), 2);
    test_stack_info(&result[0], "300 (2006)", 4);
    test_stack_info(&result[1], "Bad Boys (2006)", 4);
}

#[test]
fn stack_test_alpha_limit_of_four() {
    let files: &[&str] = &[
        "300 (2006) parta.mkv",
        "300 (2006) partb.mkv",
        "300 (2006) partc.mkv",
        "300 (2006) partd.mkv",
        "300 (2006) parte.mkv",
        "300 (2006) partf.mkv",
        "300 (2006) partg.mkv",
        "300 (2006)-trailer.mkv",
    ];
    let result = stack::resolve_files(files);
    assert_eq!(result.len(), 1);
    test_stack_info(&result[0], "300 (2006)", 4);
}

#[test]
fn stack_test_mixed() {
    let result = stack::resolve(&[
        ("Bad Boys (2006) part1.mkv", false),
        ("Bad Boys (2006) part2.mkv", false),
        ("300 (2006) part2", true),
        ("300 (2006) part3", true),
        ("300 (2006) part1", true),
    ]);
    assert_eq!(result.len(), 2);
    test_stack_info(&result[0], "300 (2006)", 3);
    test_stack_info(&result[1], "Bad Boys (2006)", 2);
}

#[test]
fn stack_test_names_without_parts() {
    let files: &[&str] = &[
        "Harry Potter and the Deathly Hallows.mkv",
        "Harry Potter and the Deathly Hallows 1.mkv",
        "Harry Potter and the Deathly Hallows 2.mkv",
        "Harry Potter and the Deathly Hallows 3.mkv",
        "Harry Potter and the Deathly Hallows 4.mkv",
    ];
    let result = stack::resolve_files(files);
    assert!(result.is_empty());
}

#[test]
fn stack_test_numbers_appearing_before_part_number() {
    let files: &[&str] = &[
        "Neverland (2011)[720p][PG][Voted 6.5][Family-Fantasy]part1.mkv",
        "Neverland (2011)[720p][PG][Voted 6.5][Family-Fantasy]part2.mkv",
    ];
    let result = stack::resolve_files(files);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
}

#[test]
fn stack_test_multi_discs() {
    let files: &[&str] = &[
        "M:/Movies (DVD)/Movies (Musical)/The Sound of Music/The Sound of Music (1965) (Disc 01)",
        "M:/Movies (DVD)/Movies (Musical)/The Sound of Music/The Sound of Music (1965) (Disc 02)",
    ];
    let result = stack::resolve_directories(files);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files.len(), 2);
}

#[test]
fn series_resolver_resolve_test() {
    let cases: &[(&str, &str)] = &[
        ("The.Show.S01", "The Show"),
        ("The.Show.S01.COMPLETE", "The Show"),
        ("S.H.O.W.S01", "S.H.O.W"),
        ("The.Show.P.I.S01", "The Show P.I"),
        ("The_Show_Season_1", "The Show"),
        ("/something/The_Show/Season 10", "The Show"),
        ("The Show", "The Show"),
        ("/some/path/The Show", "The Show"),
        ("/some/path/The Show s02e10 720p hdtv", "The Show"),
        (
            "/some/path/The Show s02e10 the episode 720p hdtv",
            "The Show",
        ),
        ("/some/path/1923 (2022)", "1923"),
        (
            "/some/path/Marvel's Agents of S.H.I.E.L.D.",
            "Marvel's Agents of S.H.I.E.L.D.",
        ),
        (
            "Marvel's.Agents.of.S.H.I.E.L.D.",
            "Marvel's Agents of S.H.I.E.L.D.",
        ),
        ("The.Show.S.H.O.W", "The Show S.H.O.W"),
        ("/some/path/Dawson's Creek", "Dawson's Creek"),
        (
            "/media/Bunker.S03.1080p.PULSAR.WEB-DL.DDP5.1.Atmos.H.264-showWEB",
            "Bunker",
        ),
        (
            "/media/Outer.Colony.S01.1080p.NOVA.WEB-DL.DDP5.1.H.264.HUN.ENG-QUASAR",
            "Outer Colony",
        ),
    ];
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|(path, name)| {
            let got = jf_naming::series::resolve(path).name;
            (got != *name).then(|| format!("{path}: got {got:?}, want {name:?}"))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn extra_rule_resolver() {
    let cases: &[(&str, Option<&str>, Option<ExtraType>)] = &[
        ("trailer.mp4", None, Some(ExtraType::Trailer)),
        ("300-trailer.mp4", None, Some(ExtraType::Trailer)),
        ("300.trailer.mp4", None, Some(ExtraType::Trailer)),
        ("300_trailer.mp4", None, Some(ExtraType::Trailer)),
        ("300 - trailer.mp4", None, Some(ExtraType::Trailer)),
        ("theme.mp3", None, Some(ExtraType::ThemeSong)),
        ("trailer.mp4", None, Some(ExtraType::Trailer)),
        ("trailer2.mp4", None, Some(ExtraType::Trailer)),
        ("trailer.mp3", None, None),
        ("300-trailer.mp4", None, Some(ExtraType::Trailer)),
        ("stuff trailerthings.mkv", None, None),
        ("theme.mp3", None, Some(ExtraType::ThemeSong)),
        ("theme.mkv", None, None),
        ("300-scene.mp4", None, Some(ExtraType::Scene)),
        ("300-scene2.mp4", None, Some(ExtraType::Scene)),
        ("300-clip.mp4", None, Some(ExtraType::Clip)),
        ("300-deleted.mp4", None, Some(ExtraType::DeletedScene)),
        ("300-deletedscene.mp4", None, Some(ExtraType::DeletedScene)),
        ("300-interview.mp4", None, Some(ExtraType::Interview)),
        (
            "300-behindthescenes.mp4",
            None,
            Some(ExtraType::BehindTheScenes),
        ),
        ("300-featurette.mp4", None, Some(ExtraType::Featurette)),
        ("300-short.mp4", None, Some(ExtraType::Short)),
        ("300-extra.mp4", None, Some(ExtraType::Unknown)),
        ("300-other.mp4", None, Some(ExtraType::Unknown)),
        ("theme-music/300.mp3", None, Some(ExtraType::ThemeSong)),
        (
            "300/theme-music/something.mp3",
            None,
            Some(ExtraType::ThemeSong),
        ),
        (
            "/data/something/Movies/300/theme-music/whoknows.mp3",
            None,
            Some(ExtraType::ThemeSong),
        ),
        (
            "behind the scenes/300.mp4",
            None,
            Some(ExtraType::BehindTheScenes),
        ),
        (
            "300/behind the scenes/something.mkv",
            None,
            Some(ExtraType::BehindTheScenes),
        ),
        (
            "/data/something/Movies/300/behind the scenes/whoknows.mp4",
            None,
            Some(ExtraType::BehindTheScenes),
        ),
        (
            "deleted scenes/300.mp4",
            None,
            Some(ExtraType::DeletedScene),
        ),
        (
            "300/deleted scenes/something.mkv",
            None,
            Some(ExtraType::DeletedScene),
        ),
        (
            "/data/something/Movies/300/deleted scenes/whoknows.mp4",
            None,
            Some(ExtraType::DeletedScene),
        ),
        ("interviews/300.mp4", None, Some(ExtraType::Interview)),
        (
            "300/interviews/something.mkv",
            None,
            Some(ExtraType::Interview),
        ),
        (
            "/data/something/Movies/300/interviews/whoknows.mp4",
            None,
            Some(ExtraType::Interview),
        ),
        ("scenes/300.mp4", None, Some(ExtraType::Scene)),
        ("300/scenes/something.mkv", None, Some(ExtraType::Scene)),
        (
            "/data/something/Movies/300/scenes/whoknows.mp4",
            None,
            Some(ExtraType::Scene),
        ),
        ("samples/300.mp4", None, Some(ExtraType::Sample)),
        ("300/samples/something.mkv", None, Some(ExtraType::Sample)),
        (
            "/data/something/Movies/300/samples/whoknows.mp4",
            None,
            Some(ExtraType::Sample),
        ),
        ("shorts/300.mp4", None, Some(ExtraType::Short)),
        ("300/shorts/something.mkv", None, Some(ExtraType::Short)),
        (
            "/data/something/Movies/300/shorts/whoknows.mp4",
            None,
            Some(ExtraType::Short),
        ),
        ("trailers/300.mp4", None, Some(ExtraType::Trailer)),
        ("300/trailers/something.mkv", None, Some(ExtraType::Trailer)),
        (
            "/data/something/Movies/300/trailers/whoknows.mp4",
            None,
            Some(ExtraType::Trailer),
        ),
        ("featurettes/300.mp4", None, Some(ExtraType::Featurette)),
        (
            "300/featurettes/something.mkv",
            None,
            Some(ExtraType::Featurette),
        ),
        (
            "/data/something/Movies/300/featurettes/whoknows.mp4",
            None,
            Some(ExtraType::Featurette),
        ),
        ("clips/300.mp4", None, Some(ExtraType::Clip)),
        ("300/clips/something.mkv", None, Some(ExtraType::Clip)),
        (
            "/data/something/Movies/300/clips/whoknows.mp4",
            None,
            Some(ExtraType::Clip),
        ),
        ("backdrops/300.mp4", None, Some(ExtraType::ThemeVideo)),
        (
            "300/backdrops/something.mkv",
            None,
            Some(ExtraType::ThemeVideo),
        ),
        (
            "/data/something/Movies/300/backdrops/whoknows.mp4",
            None,
            Some(ExtraType::ThemeVideo),
        ),
        ("extra/300.mp4", None, Some(ExtraType::Unknown)),
        ("300/extra/something.mkv", None, Some(ExtraType::Unknown)),
        (
            "/data/something/Movies/300/extra/whoknows.mp4",
            None,
            Some(ExtraType::Unknown),
        ),
        ("extras/300.mp4", None, Some(ExtraType::Unknown)),
        ("300/extras/something.mkv", None, Some(ExtraType::Unknown)),
        (
            "/data/something/Movies/300/extras/whoknows.mp4",
            None,
            Some(ExtraType::Unknown),
        ),
        ("other/300.mp4", None, Some(ExtraType::Unknown)),
        ("300/other/something.mkv", None, Some(ExtraType::Unknown)),
        (
            "/data/something/Movies/300/other/whoknows.mp4",
            None,
            Some(ExtraType::Unknown),
        ),
        ("gibberish/300.mp4", None, None),
        ("300/gibberish/something.mkv", None, None),
        (
            "/data/something/Movies/300/gibberish/whoknows.mp4",
            None,
            None,
        ),
        ("/data/something/Movies/gibberish/gibberish.mp4", None, None),
        ("not a scene/300.mp4", None, None),
        ("300/not a scene/something.mkv", None, None),
        (
            "/data/something/Movies/300/not a scene/whoknows.mp4",
            None,
            None,
        ),
        (
            "/data/something/Movies/not a scene/not a scene.mp4",
            None,
            None,
        ),
        ("The Big Short/300.mp4", None, None),
        ("300/The Big Short/something.mkv", None, None),
        (
            "/data/something/Movies/300/The Big Short/whoknows.mp4",
            None,
            None,
        ),
        (
            "/data/something/Movies/The Big Short/The Big Short.mp4",
            None,
            None,
        ),
        (
            "/data/something/theme-music/300.mp3",
            Some("/data/something/theme-music"),
            None,
        ),
        (
            "/data/something/theme-music/300/theme-music/something.mp3",
            Some("/data/something/theme-music"),
            Some(ExtraType::ThemeSong),
        ),
        (
            "/data/something/trailers/300.mp4",
            Some("/data/something/trailers"),
            None,
        ),
        (
            "/data/something/trailers/300/trailers/something.mkv",
            Some("/data/something/trailers"),
            Some(ExtraType::Trailer),
        ),
        (
            "/data/something/backdrops/300.mp4",
            Some("/data/something/backdrops"),
            None,
        ),
        (
            "/data/something/backdrops/300/backdrops/something.mkv",
            Some("/data/something/backdrops"),
            Some(ExtraType::ThemeVideo),
        ),
        (
            "/data/something/behind the scenes/300.mp4",
            Some("/data/something/behind the scenes"),
            None,
        ),
        (
            "/data/something/behind the scenes/300/behind the scenes/something.mkv",
            Some("/data/something/behind the scenes"),
            Some(ExtraType::BehindTheScenes),
        ),
        (
            "/data/something/deleted scenes/300.mp4",
            Some("/data/something/deleted scenes"),
            None,
        ),
        (
            "/data/something/deleted scenes/300/deleted scenes/something.mkv",
            Some("/data/something/deleted scenes"),
            Some(ExtraType::DeletedScene),
        ),
        (
            "/data/something/interviews/300.mp4",
            Some("/data/something/interviews"),
            None,
        ),
        (
            "/data/something/interviews/300/interviews/something.mkv",
            Some("/data/something/interviews"),
            Some(ExtraType::Interview),
        ),
        (
            "/data/something/scenes/300.mp4",
            Some("/data/something/scenes"),
            None,
        ),
        (
            "/data/something/scenes/300/scenes/something.mkv",
            Some("/data/something/scenes"),
            Some(ExtraType::Scene),
        ),
        (
            "/data/something/samples/300.mp4",
            Some("/data/something/samples"),
            None,
        ),
        (
            "/data/something/samples/300/samples/something.mkv",
            Some("/data/something/samples"),
            Some(ExtraType::Sample),
        ),
        (
            "/data/something/shorts/300.mp4",
            Some("/data/something/shorts"),
            None,
        ),
        (
            "/data/something/shorts/300/shorts/something.mkv",
            Some("/data/something/shorts"),
            Some(ExtraType::Short),
        ),
        (
            "/data/something/featurettes/300.mp4",
            Some("/data/something/featurettes"),
            None,
        ),
        (
            "/data/something/featurettes/300/featurettes/something.mkv",
            Some("/data/something/featurettes"),
            Some(ExtraType::Featurette),
        ),
        (
            "/data/something/extras/300.mp4",
            Some("/data/something/extras"),
            None,
        ),
        (
            "/data/something/extras/300/extras/something.mkv",
            Some("/data/something/extras"),
            Some(ExtraType::Unknown),
        ),
        (
            "/data/something/extra/300.mp4",
            Some("/data/something/extra"),
            None,
        ),
        (
            "/data/something/extra/300/extra/something.mkv",
            Some("/data/something/extra"),
            Some(ExtraType::Unknown),
        ),
        (
            "/data/something/other/300.mp4",
            Some("/data/something/other"),
            None,
        ),
        (
            "/data/something/other/300/other/something.mkv",
            Some("/data/something/other"),
            Some(ExtraType::Unknown),
        ),
        (
            "/data/something/clips/300.mp4",
            Some("/data/something/clips"),
            None,
        ),
        (
            "/data/something/clips/300/clips/something.mkv",
            Some("/data/something/clips"),
            Some(ExtraType::Clip),
        ),
        ("sample.mp4", None, Some(ExtraType::Sample)),
        ("300-sample.mp4", None, Some(ExtraType::Sample)),
        ("300.sample.mp4", None, Some(ExtraType::Sample)),
        ("300_sample.mp4", None, Some(ExtraType::Sample)),
        ("300 - sample.mp4", None, Some(ExtraType::Sample)),
        ("sample1.mp4", None, Some(ExtraType::Sample)),
        ("Sample2.mkv", None, Some(ExtraType::Sample)),
        ("I Live In A Trailer.mp4", None, None),
        ("The DNA Sample.mp4", None, None),
    ];
    let failures: Vec<String> = cases
        .iter()
        .filter_map(|(path, root, want)| {
            let got = video::extra_type(path, *root);
            (got != *want).then(|| format!("{path} (root {root:?}): got {got:?}, want {want:?}"))
        })
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn video_resolver_resolve_file() {
    // Upstream's stub (.disc) cases are left out: stubs aren't supported.
    let cases: &[FileCase] = &[
        (
            "/server/Movies/7 Psychos.mkv/7 Psychos.mkv",
            "mkv",
            "7 Psychos",
            None,
            None,
        ),
        (
            "/server/Movies/3 days to kill (2005)/3 days to kill (2005).mkv",
            "mkv",
            "3 days to kill",
            Some(2005),
            None,
        ),
        (
            "/server/Movies/American Psycho/American.Psycho.mkv",
            "mkv",
            "American.Psycho",
            None,
            None,
        ),
        (
            "/server/Movies/brave (2007)/brave (2006).3d.sbs.mkv",
            "mkv",
            "brave",
            Some(2006),
            None,
        ),
        (
            "/server/Movies/300 (2007)/300 (2006).3d1.sbas.mkv",
            "mkv",
            "300",
            Some(2006),
            None,
        ),
        (
            "/server/Movies/300 (2007)/300 (2006).3d.sbs.mkv",
            "mkv",
            "300",
            Some(2006),
            None,
        ),
        (
            "/server/Movies/300 (2007)/300 (2006)-trailer.mkv",
            "mkv",
            "300",
            Some(2006),
            Some(ExtraType::Trailer),
        ),
        (
            "/server/Movies/Brave (2007)/Brave (2006)-trailer.mkv",
            "mkv",
            "Brave",
            Some(2006),
            Some(ExtraType::Trailer),
        ),
        (
            "/server/Movies/300 (2007)/300 (2006).mkv",
            "mkv",
            "300",
            Some(2006),
            None,
        ),
        (
            "/server/Movies/Bad Boys (1995)/Bad Boys (1995).mkv",
            "mkv",
            "Bad Boys",
            Some(1995),
            None,
        ),
        (
            "/server/Movies/Brave (2007)/Brave (2006).mkv",
            "mkv",
            "Brave",
            Some(2006),
            None,
        ),
        (
            "/server/Movies/Rain Man 1988 REMASTERED 1080p BluRay x264 AAC - JEFF/Rain Man 1988 REMASTERED 1080p BluRay x264 AAC - JEFF.mp4",
            "mp4",
            "Rain Man",
            Some(1988),
            None,
        ),
    ];
    for (path, container, name, year, extra) in cases {
        let r = video::resolve_file(path, None).expect(path);
        assert_eq!(r.container.as_deref(), Some(*container), "{path}");
        assert_eq!(r.name, *name, "{path}");
        assert_eq!(r.year, *year, "{path}");
        assert_eq!(r.extra_type, *extra, "{path}");
    }
    assert!(video::resolve_file("", None).is_none());
    assert!(video::resolve_directory("/Server/Iron Man", true, None).is_some());
    assert!(video::resolve_directory("Batman", true, None).is_some());
    assert!(video::resolve_directory("", true, None).is_none());
}

#[test]
fn review_stack_parts_in_number_order() {
    let files: Vec<String> = (1..=10).map(|n| format!("/m/Movie part{n}.mkv")).collect();
    let refs: Vec<&str> = files.iter().map(String::as_str).collect();
    let result = stack::resolve_files(&refs);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].files, files);
}

#[test]
fn review_double_episode_is_not_a_version() {
    let files: &[&str] = &[
        "/TV/Show/Season 1/Show S01E01 - 1080p.mkv",
        "/TV/Show/Season 1/Show S01E01-E02 - 720p.mkv",
    ];
    let result = list(files, false, true);
    assert_eq!(result.len(), 2);
    assert!(result.iter().all(|r| r.alternate_versions.is_empty()));
}
