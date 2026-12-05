//! A real whole-file download copy on the CPU (SVT-AV1 + Opus in Matroska,
//! and HEVC + AAC in MP4 for Apple).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use jf_core::config::{HwAccel, Transcoding};
use jf_core::media::{MediaInfo, MediaStream};
use jf_transcode::Transcoder;
use jf_transcode::copies::{self, Device, Settings};
use jf_transcode::decision::EncoderSupport;

fn have_ffmpeg() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn clip(dir: &Path) -> PathBuf {
    let srt = dir.join("s.srt");
    std::fs::write(&srt, "1\n00:00:01,000 --> 00:00:03,000\nHello\n").unwrap();
    let p = dir.join("movie.mkv");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=24",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=300:sample_rate=48000",
        ])
        .arg("-i")
        .arg(&srt)
        .args([
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "2",
            "-t",
            "8",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-b:v",
            "8M",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "ac3",
            "-ac",
            "6",
            "-c:s",
            "srt",
        ])
        .arg(&p)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    p
}

fn info() -> MediaInfo {
    MediaInfo {
        container: Some("mkv".into()),
        bitrate: Some(8_500_000),
        run_time_ticks: Some(8 * 10_000_000),
        streams: vec![
            MediaStream {
                kind: "Video".into(),
                index: 0,
                codec: Some("h264".into()),
                width: Some(1280),
                height: Some(720),
                pixel_format: Some("yuv420p".into()),
                real_frame_rate: Some(24.0),
                ..MediaStream::default()
            },
            MediaStream {
                kind: "Audio".into(),
                index: 1,
                codec: Some("ac3".into()),
                channels: Some(6),
                ..MediaStream::default()
            },
            MediaStream {
                kind: "Subtitle".into(),
                index: 2,
                codec: Some("subrip".into()),
                ..MediaStream::default()
            },
        ],
        ..MediaInfo::default()
    }
}

fn probe(p: &Path) -> String {
    let o = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_type,codec_name,channels,height:format=duration,format_name",
            "-of",
            "compact",
        ])
        .arg(p)
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).into_owned()
}

async fn transcoder(dir: &Path) -> Transcoder {
    let cfg = Transcoding {
        hw_accel: HwAccel::None,
        ..Transcoding::default()
    };
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cfg).await;
    Transcoder::new("ffmpeg".into(), dir.join("cache"), hw, cfg)
}

#[tokio::test(flavor = "multi_thread")]
async fn android_copy_is_av1_opus_matroska_with_subtitles() {
    if !have_ffmpeg() {
        eprintln!("ffmpeg not installed; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = clip(dir.path());
    let enc = EncoderSupport {
        av1: true,
        hevc: true,
        ..EncoderSupport::CPU
    };
    let dev = Device {
        av1: true,
        hevc: true,
        apple: false,
    };
    let t = copies::plan(&info(), Some("mkv"), dev, enc, Settings::default()).unwrap();
    let spec = copies::encode_spec(src, &info(), &t);
    let out = dir.path().join("copy.mkv");
    let done = Arc::new(AtomicU64::new(0));
    let d = done.clone();
    transcoder(dir.path())
        .await
        .encode_file(
            &spec,
            t.container,
            &copies::subtitle_indexes(&info()),
            &out,
            &move |s| {
                d.fetch_max((s * 1000.0) as u64, Ordering::Relaxed);
            },
        )
        .await
        .unwrap();
    let p = probe(&out);
    eprintln!("{p}");
    assert!(p.contains("codec_name=av1"), "{p}");
    assert!(
        p.contains("codec_name=opus|codec_type=audio|channels=2"),
        "{p}"
    );
    assert!(p.contains("codec_type=subtitle"), "{p}");
    assert!(p.contains("matroska"), "{p}");
    // How far ffmpeg reports depends on its build; some lag the muxer.
    assert!(done.load(Ordering::Relaxed) > 0, "progress reported");
    assert!(!dir.path().join("copy.mkv.part").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn apple_copy_is_hevc_aac_mp4() {
    if !have_ffmpeg() {
        eprintln!("ffmpeg not installed; skipping");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = clip(dir.path());
    let enc = EncoderSupport {
        av1: true,
        hevc: true,
        ..EncoderSupport::CPU
    };
    let dev = Device {
        av1: false,
        hevc: true,
        apple: true,
    };
    let t = copies::plan(&info(), Some("mkv"), dev, enc, Settings::default()).unwrap();
    let spec = copies::encode_spec(src, &info(), &t);
    let out = dir.path().join("copy.mp4");
    transcoder(dir.path())
        .await
        .encode_file(&spec, t.container, &[], &out, &|_| {})
        .await
        .unwrap();
    let p = probe(&out);
    eprintln!("{p}");
    assert!(p.contains("codec_name=hevc"), "{p}");
    assert!(p.contains("codec_name=aac"), "{p}");
    assert!(!p.contains("subtitle"), "{p}");
    assert!(p.contains("mp4"), "{p}");
    // Fragmented, with the (empty) index at the front: written front to
    // back, so the iPhone can download it while it is made.
    let head = std::fs::read(&out).unwrap();
    let moov = head.windows(4).position(|w| w == b"moov").unwrap();
    let moof = head.windows(4).position(|w| w == b"moof").unwrap();
    let mdat = head.windows(4).position(|w| w == b"mdat").unwrap();
    assert!(moov < moof && moof < mdat);
}
