//! Probing a real file made with ffmpeg (skipped when ffmpeg is missing).

use std::path::Path;
use std::process::Command;

use jf_media::Prober;

fn have(cmd: &str) -> bool {
    Command::new(cmd).arg("-version").output().is_ok()
}

#[tokio::test]
async fn probes_a_generated_file() {
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("ffmpeg not installed; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Probe.mkv");
    let meta = dir.path().join("chapters.txt");
    std::fs::write(
        &meta,
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=1000\ntitle=Opening\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=1000\nEND=2000\ntitle=Middle\n",
    )
    .unwrap();
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=1280x720:rate=24",
        ])
        .args(["-f", "lavfi", "-i", "sine=duration=2"])
        .arg("-i")
        .arg(&meta)
        .args(["-map", "0", "-map", "1", "-map_metadata", "2"])
        .args(["-c:v", "libx264", "-c:a", "aac", "-ac", "2"])
        .args([
            "-metadata:s:a:0",
            "language=eng",
            "-disposition:a:0",
            "default",
        ])
        .arg(&path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    std::fs::write(
        dir.path().join("Probe.en.srt"),
        b"1\n00:00:00,000 --> 00:00:01,000\nHi\n",
    )
    .unwrap();

    let info = Prober::new("ffprobe", 2)
        .probe(Path::new(&path))
        .await
        .unwrap();
    assert_eq!(info.container.as_deref(), Some("mkv"));
    let ticks = info.run_time_ticks.unwrap();
    assert!((19_000_000..=21_000_000).contains(&ticks), "{ticks}");
    assert_eq!(info.chapters.len(), 2);
    assert_eq!(info.chapters[1].name.as_deref(), Some("Middle"));
    assert_eq!(info.chapters[1].start_position_ticks, 10_000_000);

    let video = info.streams.iter().find(|s| s.kind == "Video").unwrap();
    assert_eq!((video.width, video.height), (Some(1280), Some(720)));
    assert_eq!(video.display_title.as_deref(), Some("720p H264 SDR"));
    assert_eq!(video.average_frame_rate, Some(24.0));
    let audio = info.streams.iter().find(|s| s.kind == "Audio").unwrap();
    assert_eq!(
        audio.display_title.as_deref(),
        Some("English - AAC - Stereo - Default")
    );

    let subs = jf_media::subtitles::external_subtitles(&path, 2);
    assert_eq!(subs.len(), 1);
    assert_eq!(
        subs[0].display_title.as_deref(),
        Some("English - SUBRIP - External")
    );
}
