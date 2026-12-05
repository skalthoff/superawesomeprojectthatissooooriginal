//! Tag reading on real files made with ffmpeg (installed in CI).

use std::path::{Path, PathBuf};
use std::process::Command;

use jf_music::names::TagOptions;
use jf_music::{art, tags};

/// One second of silence in `name`, encoded with `codec` and tagged with
/// `meta` (key, value).
pub fn make(dir: &Path, name: &str, codec: &[&str], meta: &[(&str, &str)]) -> PathBuf {
    let out = dir.join(name);
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("anullsrc=r=44100:cl=stereo")
        .args(["-t", "1"])
        .args(codec);
    for (k, v) in meta {
        cmd.arg("-metadata").arg(format!("{k}={v}"));
    }
    let status = cmd.arg(&out).status().expect("ffmpeg must be installed");
    assert!(status.success(), "ffmpeg failed for {name}");
    out
}

fn has(t: &tags::AudioTags, provider: &str, value: &str) -> bool {
    t.provider_ids
        .iter()
        .any(|(k, v)| *k == provider && v == value)
}

#[test]
fn flac_vorbis_comments() {
    let d = tempfile::tempdir().unwrap();
    let p = make(
        d.path(),
        "01.flac",
        &["-c:a", "flac"],
        &[
            ("title", "Tired of Sex"),
            ("album", "Pinkerton"),
            ("artist", "Weezer"),
            ("album_artist", "Weezer"),
            ("genre", "Rock"),
            ("track", "1/10"),
            ("disc", "1/1"),
            ("date", "1996-09-24"),
            (
                "MUSICBRAINZ_ALBUMID",
                "0b3c8e4d-0b1a-4b1e-9a0b-3a7b2a1c0d9e",
            ),
            (
                "MUSICBRAINZ_ARTISTID",
                "6fe07aa5-fec0-4eca-a456-f29bff451b04",
            ),
            (
                "MUSICBRAINZ_TRACKID",
                "11111111-2222-3333-4444-555555555555",
            ),
            ("REPLAYGAIN_TRACK_GAIN", "-7.25 dB"),
            ("ISRC", "us-gf1-96-00012"),
            ("BARCODE", "0 720642 50072 7"),
            ("LYRICS", "[00:01.00]Hello"),
        ],
    );
    let t = tags::read(&p, &TagOptions::default()).unwrap();
    assert_eq!(t.title.as_deref(), Some("Tired of Sex"));
    assert_eq!(t.album.as_deref(), Some("Pinkerton"));
    assert_eq!(t.artists, ["Weezer"]);
    assert_eq!(t.album_artists, ["Weezer"]);
    assert_eq!(t.genres, ["Rock"]);
    assert_eq!(t.track_number, Some(1));
    assert_eq!(t.disc_number, Some(1));
    assert_eq!(t.year, Some(1996));
    assert_eq!(t.premiere_date.unwrap().to_string(), "1996-09-24");
    assert!(has(
        &t,
        "MusicBrainzAlbum",
        "0b3c8e4d-0b1a-4b1e-9a0b-3a7b2a1c0d9e"
    ));
    assert!(has(
        &t,
        "MusicBrainzArtist",
        "6fe07aa5-fec0-4eca-a456-f29bff451b04"
    ));
    // MUSICBRAINZ_TRACKID holds the recording id, as Picard writes it.
    assert!(has(
        &t,
        "MusicBrainzRecording",
        "11111111-2222-3333-4444-555555555555"
    ));
    assert!(has(&t, "Isrc", "USGF19600012"));
    assert!(has(&t, "Barcode", "0720642500727"));
    assert_eq!(t.normalization_gain, Some(-7.25));
    assert!(t.has_embedded_lyrics);
    assert_eq!(
        tags::embedded_lyrics(&p).as_deref(),
        Some("[00:01.00]Hello")
    );

    let m = &t.media;
    assert_eq!(m.container.as_deref(), Some("flac"));
    let ticks = m.run_time_ticks.unwrap();
    assert!((9_000_000..=11_000_000).contains(&ticks), "{ticks}");
    let s = &m.streams[0];
    assert_eq!(s.kind, "Audio");
    assert_eq!(s.codec.as_deref(), Some("flac"));
    assert_eq!(s.sample_rate, Some(44100));
    assert_eq!(s.channels, Some(2));
    assert_eq!(s.channel_layout.as_deref(), Some("stereo"));
    assert_eq!(s.bit_depth, Some(16));
}

#[test]
fn mp3_m4a_and_opus() {
    let d = tempfile::tempdir().unwrap();
    let mp3 = make(
        d.path(),
        "a.mp3",
        &["-c:a", "libmp3lame", "-b:a", "128k", "-id3v2_version", "4"],
        &[("title", "Song"), ("artist", "Someone"), ("track", "3")],
    );
    let t = tags::read(&mp3, &TagOptions::default()).unwrap();
    assert_eq!(t.title.as_deref(), Some("Song"));
    assert_eq!(t.artists, ["Someone"]);
    // No album artist tag: falls back to the artists.
    assert_eq!(t.album_artists, ["Someone"]);
    assert_eq!(t.track_number, Some(3));
    assert_eq!(t.media.container.as_deref(), Some("mp3"));
    assert_eq!(t.media.streams[0].codec.as_deref(), Some("mp3"));
    assert!(!t.has_embedded_lyrics);

    let m4a = make(
        d.path(),
        "b.m4a",
        &["-c:a", "aac", "-b:a", "96k"],
        &[("title", "Tune"), ("album_artist", "Band")],
    );
    let t = tags::read(&m4a, &TagOptions::default()).unwrap();
    assert_eq!(t.title.as_deref(), Some("Tune"));
    assert_eq!(t.album_artists, ["Band"]);
    assert_eq!(t.media.container.as_deref(), Some("m4a"));
    assert_eq!(t.media.streams[0].codec.as_deref(), Some("aac"));

    let opus = make(
        d.path(),
        "c.opus",
        &["-c:a", "libopus", "-b:a", "64k"],
        &[("title", "Quiet"), ("artist", "Me")],
    );
    let t = tags::read(&opus, &TagOptions::default()).unwrap();
    assert_eq!(t.title.as_deref(), Some("Quiet"));
    assert_eq!(t.media.container.as_deref(), Some("ogg"));
    assert_eq!(t.media.streams[0].codec.as_deref(), Some("opus"));
}

#[test]
fn embedded_cover_art() {
    let d = tempfile::tempdir().unwrap();
    // A 2x2 PNG as the attached picture of an MP3.
    let png = d.path().join("cover.png");
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=2x2",
            "-frames:v",
            "1",
        ])
        .arg(&png)
        .status()
        .unwrap();
    assert!(status.success());
    let mp3 = d.path().join("art.mp3");
    let status = Command::new("ffmpeg")
        .args([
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
            "-metadata:s:v",
            "comment=Cover (front)",
            "-disposition:v",
            "attached_pic",
        ])
        .arg(&mp3)
        .status()
        .unwrap();
    assert!(status.success());
    let img = art::front_cover(&mp3).expect("cover");
    assert_eq!(img.extension, "png");
    assert!(img.data.starts_with(b"\x89PNG"));
    assert!(art::front_cover(&png).is_none());
}

#[test]
fn unreadable_files_are_errors() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("junk.mp3");
    std::fs::write(&p, b"not audio at all").unwrap();
    assert!(tags::read(&p, &TagOptions::default()).is_err());
}

#[test]
fn isrc_and_barcode_normalised() {
    assert_eq!(tags::isrc("USRC17607839").as_deref(), Some("USRC17607839"));
    assert_eq!(
        tags::isrc("gb-aye-07-00123").as_deref(),
        Some("GBAYE0700123")
    );
    // First valid value of a multi-valued tag.
    assert_eq!(
        tags::isrc("unknown;USRC17607839").as_deref(),
        Some("USRC17607839")
    );
    assert_eq!(tags::isrc("USRC1760783"), None);
    assert_eq!(tags::isrc("12RC17607839"), None);
    assert_eq!(
        tags::barcode("0 720642 50072 7").as_deref(),
        Some("0720642500727")
    );
    assert_eq!(
        tags::barcode("602537351107").as_deref(),
        Some("602537351107")
    );
    assert_eq!(tags::barcode("CAT-123"), None);
    assert_eq!(tags::barcode("none"), None);
}
