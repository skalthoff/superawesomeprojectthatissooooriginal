//! Real ffmpeg runs on the CPU: the self-test's alignment checks, and the
//! manager's seek-restart and caching behaviour.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use jf_core::config::{HwAccel, Transcoding};
use jf_transcode::command::{EncodeSpec, VideoIn, VideoOut};
use jf_transcode::decision::AudioTarget;
use jf_transcode::ladder::Level;
use jf_transcode::segments::Layout;
use jf_transcode::types::{AudioCodec, HdrHandling, SegmentContainer, VideoCodec};
use jf_transcode::{Stream, Transcoder};

fn have_ffmpeg() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn cpu_config() -> Transcoding {
    Transcoding {
        hw_accel: HwAccel::None,
        max_cpu_jobs: 4,
        ..Transcoding::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn selftest_passes_on_the_cpu() {
    if !have_ffmpeg() {
        eprintln!("ffmpeg not installed; skipping");
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let work =
        std::env::var_os("SELFTEST_KEEP").map_or_else(|| work.path().to_owned(), PathBuf::from);
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    assert!(hw.accel.is_none());
    let r =
        jf_transcode::selftest::run(Path::new("ffmpeg"), Path::new("ffprobe"), &hw, &work).await;
    for l in &r.lines {
        eprintln!("{l}");
    }
    assert_eq!(r.failures, 0);
    assert!(r.lines.iter().any(|l| l.starts_with("ok    cpu h264:")));
}

fn clip(dir: &Path) -> PathBuf {
    let p = dir.join("movie.mkv");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=24000/1001",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=300:sample_rate=48000",
            "-t",
            "30",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "250",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "ac3",
        ])
        .arg(&p)
        .status()
        .unwrap();
    assert!(ok.success());
    p
}

fn spec(input: PathBuf, container: SegmentContainer) -> EncodeSpec {
    EncodeSpec {
        input,
        video_in: VideoIn {
            index: 0,
            codec: "h264".into(),
            pix_fmt: Some("yuv420p".into()),
            width: 640,
            height: 360,
            ..VideoIn::default()
        },
        audio_index: Some(1),
        layout: Layout::new(30.0, Some(23.976), 3.0),
        container,
        video_out: VideoOut::Encode {
            codec: VideoCodec::H264,
            hdr: HdrHandling::Sdr,
            level: Level {
                width: 426,
                height: 240,
                video_bitrate: 500_000,
            },
        },
        audio_out: Some(AudioTarget::Encode {
            codec: AudioCodec::Aac,
            channels: 2,
            bitrate: Some(128_000),
        }),
        burn_in: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn seeks_start_new_encodes_and_segments_are_kept() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let input = clip(tmp.path());
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    let tc = Transcoder::new("ffmpeg".into(), tmp.path().join("cache"), hw, cpu_config());
    let stream = Stream::new(spec(input, SegmentContainer::Ts));
    assert_eq!(stream.spec.layout.count(), 10);

    let s0 = tc.segment(&stream, "session-a", 0).await.unwrap();
    assert!(s0.ends_with("cpu/0.ts"));
    // A seek far ahead starts a second encode there instead of waiting.
    let t = Instant::now();
    let s7 = tc.segment(&stream, "session-a", 7).await.unwrap();
    assert!(s7.exists());
    assert!(t.elapsed().as_secs() < 20);
    // Segments before 7 that the first encode didn't reach were never
    // made by the second; but everything up to 9 now exists or arrives.
    for n in [8, 9] {
        tc.segment(&stream, "session-a", n).await.unwrap();
    }
    // Seeking back to 0 is a cache hit.
    let t = Instant::now();
    let again = tc.segment(&stream, "session-a", 0).await.unwrap();
    assert_eq!(again, s0);
    assert!(t.elapsed().as_millis() < 200);
    // A second viewer shares the cache.
    let other = tc.segment(&stream, "session-b", 9).await.unwrap();
    assert_eq!(other, s7.with_file_name("9.ts"));
    // Out of range.
    assert!(tc.segment(&stream, "session-a", 10).await.is_err());

    tc.stop_owner("session-a");
    tc.stop_owner("session-b");
    for _ in 0..50 {
        if tc.jobs().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(tc.jobs().is_empty());
    // No partial files left behind.
    let leftovers: Vec<_> = std::fs::read_dir(s0.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.ends_with(".tmp") || n.ends_with(".m3u8")
        })
        .collect();
    assert!(leftovers.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn fmp4_init_segment() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let input = clip(tmp.path());
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    let tc = Transcoder::new("ffmpeg".into(), tmp.path().join("cache"), hw, cpu_config());
    let stream = Stream::new(spec(input, SegmentContainer::Mp4));
    let init = tc.init_segment(&stream, "s", 3).await.unwrap();
    assert!(init.ends_with("init.mp4"));
    assert!(std::fs::metadata(&init).unwrap().len() > 0);
    let seg = tc.segment(&stream, "s", 3).await.unwrap();
    // Header plus segment is a playable file starting at segment 3's time
    // (plus the fixed timestamp base).
    let mut bytes = std::fs::read(&init).unwrap();
    bytes.extend(std::fs::read(&seg).unwrap());
    let joined = tmp.path().join("joined.mp4");
    std::fs::write(&joined, bytes).unwrap();
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=start_time",
            "-of",
            "csv=p=0",
        ])
        .arg(&joined)
        .output()
        .unwrap();
    let start: f64 = String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.trim().parse().ok())
        .unwrap();
    let expected = 3.0 * stream.spec.layout.segment + jf_transcode::segments::TIMESTAMP_BASE;
    assert!((start - expected).abs() < 0.05, "{start} vs {expected}");
    tc.stop_owner("s");
}
