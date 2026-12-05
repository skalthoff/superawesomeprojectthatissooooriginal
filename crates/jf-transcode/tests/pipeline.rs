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
        audio_sample_rate: None,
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

/// A clip whose keyframes come at uneven times, as in real films.
fn uneven_clip(dir: &Path) -> PathBuf {
    let p = dir.join("remux.mkv");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=24000/1001",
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
            "-bf",
            "2",
            "-x264-params",
            "keyint=500:scenecut=0",
            "-force_key_frames",
            "0,1.2,2.0,3.7,4.1,6.0,6.05,8.3,10.0,11.1,13.9,16.0,17.5,20.2,22.0,24.4,27.0,28.8",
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

fn probe_lines(file: &Path, args: &[&str]) -> Vec<String> {
    let out = Command::new("ffprobe")
        .args(["-v", "error"])
        .args(args)
        .arg(file)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The first video packet's (pts, keyframe) in a TS file.
fn first_video_packet(file: &Path) -> (f64, bool) {
    let l = probe_lines(
        file,
        &[
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts_time,flags",
            "-of",
            "csv=p=0",
            "-read_intervals",
            "%+#1",
        ],
    );
    let mut f = l[0].split(',');
    let pts = f.next().unwrap().parse().unwrap();
    (pts, f.next().unwrap().starts_with('K'))
}

#[tokio::test(flavor = "multi_thread")]
async fn remux_cuts_at_keyframes_from_any_start() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let input = uneven_clip(tmp.path());
    let kf = jf_transcode::keyframes::matroska(&input, 0)
        .unwrap()
        .expect("cues");
    // The Cues list the same keyframes ffprobe finds.
    let probed: Vec<f64> = probe_lines(
        &input,
        &[
            "-select_streams",
            "v:0",
            "-skip_frame",
            "nokey",
            "-show_entries",
            "frame=pts_time",
            "-of",
            "csv=p=0",
        ],
    )
    .iter()
    .filter_map(|l| l.trim_end_matches(',').parse().ok())
    .collect();
    assert_eq!(kf.len(), probed.len(), "{kf:?} vs {probed:?}");
    for (a, b) in kf.iter().zip(&probed) {
        assert!((a - b).abs() < 0.002, "{kf:?} vs {probed:?}");
    }
    let start_time: f64 = probe_lines(
        &input,
        &["-show_entries", "format=start_time", "-of", "csv=p=0"],
    )[0]
    .parse()
    .unwrap();

    let layout = Layout::keyframes(30.0, &kf, 3.0);
    let mut sp = spec(input, SegmentContainer::Ts);
    sp.layout = layout.clone();
    sp.video_out = VideoOut::Copy;
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    let stream = Stream::new(sp);
    let count = layout.count();
    eprintln!(
        "keyframes {kf:?}\ncuts {:?}\nstart time {start_time}",
        layout.cuts
    );
    assert!(count >= 7, "{:?}", layout.cuts);
    let check = |n: u32, seg: &Path| {
        let (pts, key) = first_video_packet(seg);
        let base = jf_transcode::segments::TIMESTAMP_BASE - start_time;
        let want = layout.start(n).max(kf[0]) + base;
        assert!(key, "segment {n} starts with a keyframe");
        assert!((pts - want).abs() < 0.01, "segment {n}: {pts} vs {want}");
        // Nothing from the next segment.
        if n + 1 < count {
            let next = layout.start(n + 1) + base;
            let last = probe_lines(
                seg,
                &[
                    "-select_streams",
                    "v:0",
                    "-show_entries",
                    "packet=pts_time",
                    "-of",
                    "csv=p=0",
                ],
            )
            .iter()
            .filter_map(|l| l.trim_end_matches(',').parse::<f64>().ok())
            .fold(0.0, f64::max);
            assert!(
                last < next,
                "segment {n} runs to {last}, next starts {next}"
            );
        }
    };
    // A copy started at each of these segments (a seek) cuts the same.
    for (i, start) in [0, 2, 4, count - 1].into_iter().enumerate() {
        let tc = Transcoder::new(
            "ffmpeg".into(),
            tmp.path().join(format!("cache-{i}")),
            hw.clone(),
            cpu_config(),
        );
        for n in start..(start + 2).min(count) {
            let seg = tc.segment(&stream, "remux", n).await.unwrap();
            check(n, &seg);
        }
    }
    // Seek ahead, then back: the second copy stops at the first's segments.
    let tc = Transcoder::new("ffmpeg".into(), tmp.path().join("cache"), hw, cpu_config());
    for n in [count - 2, 1, 0, 2, 3, count - 3, count - 1] {
        let seg = tc.segment(&stream, "remux", n).await.unwrap();
        check(n, &seg);
    }
    // fMP4: the header plus a segment from a seek is a playable file.
    let mut sp = (*stream.spec).clone();
    sp.container = SegmentContainer::Mp4;
    let mp4 = Stream::new(sp);
    let init = tc.init_segment(&mp4, "remux-mp4", 3).await.unwrap();
    let seg = tc.segment(&mp4, "remux-mp4", 3).await.unwrap();
    let mut bytes = std::fs::read(&init).unwrap();
    bytes.extend(std::fs::read(&seg).unwrap());
    let joined = tmp.path().join("joined.mp4");
    std::fs::write(&joined, bytes).unwrap();
    let (pts, key) = first_video_packet(&joined);
    let want = layout.start(3) - start_time + jf_transcode::segments::TIMESTAMP_BASE;
    assert!(
        key && (pts - want).abs() < 0.01,
        "fMP4 segment 3: {pts} vs {want}"
    );
    let frames = probe_lines(
        &joined,
        &[
            "-select_streams",
            "v:0",
            "-count_frames",
            "-show_entries",
            "stream=nb_read_frames",
            "-of",
            "csv=p=0",
        ],
    );
    let expected = ((layout.start(4) - layout.start(3)) * 24000.0 / 1001.0).round() as i64;
    let got: i64 = frames[0].trim_end_matches(',').parse().unwrap();
    assert!(
        (got - expected).abs() <= 1,
        "{got} frames, expected {expected}"
    );
    tc.stop_owner("remux-mp4");

    tc.stop_owner("remux");
    for _ in 0..50 {
        if tc.jobs().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    // The GOP files are gone.
    let dir = tc.segment(&stream, "remux", 0).await.unwrap();
    let leftovers: Vec<_> = std::fs::read_dir(dir.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("gop-") || n.ends_with(".joining"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// An AV1 Matroska file remuxes into fMP4 segments that play.
#[tokio::test(flavor = "multi_thread")]
async fn av1_remuxes_into_fmp4() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("av1.mkv");
    let made = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=24",
            "-t",
            "12",
            "-c:v",
            "libsvtav1",
            "-preset",
            "12",
            "-g",
            "48",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(&input)
        .status()
        .unwrap();
    if !made.success() {
        eprintln!("no libsvtav1; skipping");
        return;
    }
    let kf = jf_transcode::keyframes::matroska(&input, 0)
        .unwrap()
        .expect("cues");
    let layout = Layout::keyframes(12.0, &kf, 3.0);
    let mut sp = spec(input, SegmentContainer::Mp4);
    sp.video_in.codec = "av1".into();
    sp.video_in.width = 320;
    sp.video_in.height = 180;
    sp.audio_index = None;
    sp.audio_out = None;
    sp.layout = layout.clone();
    sp.video_out = VideoOut::Copy;
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    let tc = Transcoder::new("ffmpeg".into(), tmp.path().join("cache"), hw, cpu_config());
    let stream = Stream::new(sp);
    let n = layout.count() - 2;
    let init = tc.init_segment(&stream, "av1", n).await.unwrap();
    let seg = tc.segment(&stream, "av1", n).await.unwrap();
    let mut bytes = std::fs::read(&init).unwrap();
    bytes.extend(std::fs::read(&seg).unwrap());
    let joined = tmp.path().join("joined.mp4");
    std::fs::write(&joined, bytes).unwrap();
    let codec = probe_lines(
        &joined,
        &[
            "-show_entries",
            "stream=codec_name,codec_tag_string",
            "-of",
            "csv=p=0",
        ],
    );
    assert_eq!(codec, vec!["av1,av01".to_owned()]);
    let (pts, key) = first_video_packet(&joined);
    let want = layout.start(n) + jf_transcode::segments::TIMESTAMP_BASE;
    assert!(key && (pts - want).abs() < 0.01, "{pts} vs {want}");
    tc.stop_owner("av1");
}

/// Remuxed segments keep sound and picture together, from the start and
/// after a seek, and their audio runs on without holes.
#[tokio::test(flavor = "multi_thread")]
async fn remux_keeps_audio_in_sync() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("marked.mkv");
    let (v, a) = jf_transcode::avsync::marked_sources("testsrc2=size=320x180:rate=24000/1001");
    let ok = Command::new("ffmpeg")
        .args([
            "-v", "error", "-f", "lavfi", "-i", &v, "-f", "lavfi", "-i", &a,
        ])
        .args([
            "-t",
            "30",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-bf",
            "2",
        ])
        .args(["-x264-params", "keyint=500:scenecut=0"])
        .args([
            "-force_key_frames",
            "0,1.2,2.0,3.7,4.1,6.0,6.05,8.3,10.0,11.1,13.9,16.0,17.5,20.2,22.0,24.4,27.0,28.8",
        ])
        .args(["-pix_fmt", "yuv420p", "-c:a", "flac"])
        .arg(&input)
        .status()
        .unwrap();
    assert!(ok.success());
    let kf = jf_transcode::keyframes::matroska(&input, 0)
        .unwrap()
        .unwrap();
    let layout = Layout::keyframes(30.0, &kf, 3.0);
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    for container in [SegmentContainer::Ts, SegmentContainer::Mp4] {
        let mut sp = spec(input.clone(), container);
        sp.layout = layout.clone();
        sp.video_out = VideoOut::Copy;
        let stream = Stream::new(sp);
        let ext = container.extension();
        let count = layout.count();
        let mut report = Vec::new();
        let mut worst_offset: f64 = 0.0;
        let mut worst_hole: f64 = 0.0;
        // From the start, and from a seek to segment 4 (a fresh cache).
        for (run, start) in [(0, 0), (1, 4)] {
            let tc = Transcoder::new(
                "ffmpeg".into(),
                tmp.path().join(format!("cache-{ext}-{run}")),
                hw.clone(),
                cpu_config(),
            );
            let mut prev_end: Option<f64> = None;
            let mut init = None;
            for n in start..count {
                let seg = tc.segment(&stream, "s", n).await.unwrap();
                let file = if container == SegmentContainer::Mp4 {
                    let i = match &init {
                        Some(i) => i,
                        None => init.insert(tc.init_segment(&stream, "s", start).await.unwrap()),
                    };
                    let mut bytes = std::fs::read(i).unwrap();
                    bytes.extend(std::fs::read(&seg).unwrap());
                    let j = tmp.path().join(format!("j-{run}-{n}.mp4"));
                    std::fs::write(&j, bytes).unwrap();
                    j
                } else {
                    seg
                };
                let m = jf_transcode::avsync::marks(Path::new("ffmpeg"), &file)
                    .await
                    .unwrap();
                let s = jf_transcode::avsync::spans(Path::new("ffprobe"), &file)
                    .await
                    .unwrap();
                for o in m.offsets() {
                    worst_offset = worst_offset.max(o.abs());
                }
                let (a0, a1) = s.audio.unwrap();
                let (v0, _) = s.video.unwrap();
                if let Some(e) = prev_end {
                    worst_hole = worst_hole.max((a0 - e).abs());
                }
                prev_end = Some(a1);
                report.push(format!(
                    "{ext} run {run} seg {n}: video {v0:.3} audio {a0:.3}..{a1:.3} offsets {:?}",
                    m.offsets()
                ));
            }
            tc.stop_owner("s");
        }
        eprintln!("{}", report.join("\n"));
        assert!(worst_offset < 0.045, "{ext}: A/V offset {worst_offset}");
        assert!(worst_hole < 0.05, "{ext}: audio hole {worst_hole}");
    }
}

/// A hole in the source's audio comes out filled, with sound and picture
/// still together after it.
#[tokio::test(flavor = "multi_thread")]
async fn audio_holes_are_filled() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("holes.mkv");
    let (v, a) = jf_transcode::avsync::marked_sources("testsrc2=size=320x180:rate=24000/1001");
    let ok = Command::new("ffmpeg")
        .args([
            "-v", "error", "-f", "lavfi", "-i", &v, "-f", "lavfi", "-i", &a,
        ])
        // Half a second of audio missing, its timestamps kept.
        .args(["-af", "aselect='not(between(t,7.3,7.8))'"])
        .args([
            "-t",
            "30",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "48",
        ])
        .args(["-pix_fmt", "yuv420p", "-c:a", "flac"])
        .arg(&input)
        .status()
        .unwrap();
    assert!(ok.success());
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    let tc = Transcoder::new("ffmpeg".into(), tmp.path().join("cache"), hw, cpu_config());
    let mut sp = spec(input, SegmentContainer::Ts);
    sp.video_in.width = 320;
    sp.video_in.height = 180;
    let stream = Stream::new(sp);
    let mut worst_gap: f64 = 0.0;
    let mut worst_offset: f64 = 0.0;
    for n in 0..stream.spec.layout.count() {
        let seg = tc.segment(&stream, "h", n).await.unwrap();
        let s = jf_transcode::avsync::spans(Path::new("ffprobe"), &seg)
            .await
            .unwrap();
        worst_gap = worst_gap.max(s.audio_gap);
        for o in jf_transcode::avsync::offsets(Path::new("ffmpeg"), &seg)
            .await
            .unwrap()
        {
            worst_offset = worst_offset.max(o.abs());
        }
    }
    tc.stop_owner("h");
    assert!(worst_gap < 0.03, "audio hole of {worst_gap} s left");
    assert!(worst_offset < 0.045, "A/V offset {worst_offset} s");
}

/// fMP4 encodes keep sound and picture together even for players that
/// ignore edit lists (Firefox's MSE through hls.js).
#[tokio::test(flavor = "multi_thread")]
async fn fmp4_encodes_need_no_edit_list() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("marked.mkv");
    let (v, a) = jf_transcode::avsync::marked_sources("testsrc2=size=320x180:rate=24000/1001");
    let ok = Command::new("ffmpeg")
        .args([
            "-v", "error", "-f", "lavfi", "-i", &v, "-f", "lavfi", "-i", &a,
        ])
        .args([
            "-t",
            "30",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "48",
        ])
        .args(["-pix_fmt", "yuv420p", "-c:a", "flac"])
        .arg(&input)
        .status()
        .unwrap();
    assert!(ok.success());
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    let tc = Transcoder::new("ffmpeg".into(), tmp.path().join("cache"), hw, cpu_config());
    let mut sp = spec(input, SegmentContainer::Mp4);
    sp.video_in.width = 320;
    sp.video_in.height = 180;
    sp.video_out = VideoOut::Encode {
        codec: VideoCodec::Hevc,
        hdr: HdrHandling::Sdr,
        level: Level {
            width: 320,
            height: 180,
            video_bitrate: 500_000,
        },
    };
    let stream = Stream::new(sp);
    let mut worst: f64 = 0.0;
    let mut marks = 0;
    // From the start and from a seek.
    for start in [0, 5] {
        let init = tc.init_segment(&stream, "f", start).await.unwrap();
        for n in start..start + 2 {
            let seg = tc.segment(&stream, "f", n).await.unwrap();
            let mut bytes = std::fs::read(&init).unwrap();
            bytes.extend(std::fs::read(&seg).unwrap());
            let j = tmp.path().join(format!("j-{start}-{n}.mp4"));
            std::fs::write(&j, bytes).unwrap();
            for o in jf_transcode::avsync::offsets(Path::new("ffmpeg"), &j)
                .await
                .unwrap()
            {
                marks += 1;
                worst = worst.max(o.abs());
            }
        }
        tc.stop_owner("f");
    }
    assert!(marks > 4, "{marks} marks");
    assert!(worst < 0.045, "A/V offset {worst} s");
}

/// Skipping to the next episode and back: the skipped-from encode stops
/// as soon as the device starts another play session, and what it made
/// stays cached for coming back.
#[tokio::test(flavor = "multi_thread")]
async fn a_device_moving_on_stops_its_previous_encodes() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let input = clip(tmp.path());
    let next = tmp.path().join("next.mkv");
    std::fs::copy(&input, &next).unwrap();
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    let tc = Transcoder::new("ffmpeg".into(), tmp.path().join("cache"), hw, cpu_config());
    let ep1 = Stream::new(spec(input, SegmentContainer::Ts));
    let ep2 = Stream::new(spec(next, SegmentContainer::Ts));

    tc.claim("phone", "play-1");
    let s0 = tc.segment(&ep1, "play-1", 0).await.unwrap();
    assert!(tc.jobs().iter().any(|j| j.owner == "play-1"));
    // On to the next episode.
    tc.claim("phone", "play-2");
    tc.segment(&ep2, "play-2", 0).await.unwrap();
    for _ in 0..50 {
        if tc.jobs().iter().all(|j| j.owner != "play-1") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(tc.jobs().iter().all(|j| j.owner != "play-1"));
    // A late request from the replaced session starts nothing, and
    // doesn't take the device back.
    tc.claim("phone", "play-1");
    assert!(tc.segment(&ep1, "play-1", 5).await.is_err());
    assert!(tc.jobs().iter().all(|j| j.owner != "play-1"));
    // And back: a new play session, served from the cache.
    tc.claim("phone", "play-3");
    let t = Instant::now();
    assert_eq!(tc.segment(&ep1, "play-3", 0).await.unwrap(), s0);
    assert!(t.elapsed().as_millis() < 200);
    // Stopping by device id stops its current session.
    tc.stop_owner("phone");
    for _ in 0..50 {
        if tc.jobs().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(tc.jobs().is_empty());
}

/// A copy's first segment comes as soon as its GOPs are written, not when
/// ffmpeg has been through the whole file (an episode whose audio is
/// re-encoded took longer than people wait).
#[tokio::test(flavor = "multi_thread")]
async fn a_long_remux_starts_before_the_copy_ends() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("long.mkv");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=24",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440"])
        .args([
            "-t",
            "900",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "48",
        ])
        .args(["-c:a", "ac3", "-ac", "6", "-b:a", "384k"])
        .arg(&input)
        .status()
        .unwrap();
    assert!(ok.success());
    let kf = jf_transcode::keyframes::matroska(&input, 0)
        .unwrap()
        .unwrap();
    let layout = Layout::keyframes(900.0, &kf, 3.0);
    let mut sp = spec(input, SegmentContainer::Ts);
    sp.layout = layout;
    sp.video_out = VideoOut::Copy;
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    let tc = Transcoder::new("ffmpeg".into(), tmp.path().join("cache"), hw, cpu_config());
    let stream = Stream::new(sp);
    let t = Instant::now();
    tc.segment(&stream, "remux", 0).await.unwrap();
    let first = t.elapsed();
    // The whole copy takes about 20 s here (the audio is re-encoded).
    assert!(
        first < std::time::Duration::from_secs(5),
        "segment 0 took {first:?}"
    );
    tc.stop_owner("remux");
}

/// An encode that gets far ahead of the player pauses, and the same
/// encode carries on when the player catches up: no restart (and no new
/// encode starting mid-episode) every 30 segments.
#[tokio::test(flavor = "multi_thread")]
async fn an_encode_far_ahead_pauses_and_resumes() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("long.mkv");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=24",
        ])
        .args(["-f", "lavfi", "-i", "sine=frequency=440"])
        .args(["-t", "300", "-c:v", "libx264", "-preset", "ultrafast"])
        .args(["-c:a", "aac"])
        .arg(&input)
        .status()
        .unwrap();
    assert!(ok.success());
    let mut sp = spec(input, SegmentContainer::Ts);
    sp.layout = Layout::new(300.0, Some(24.0), 3.0);
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &cpu_config()).await;
    let tc = Transcoder::new("ffmpeg".into(), tmp.path().join("cache"), hw, cpu_config());
    let stream = Stream::new(sp);
    tc.segment(&stream, "p", 0).await.unwrap();
    // It runs 30 segments ahead, then holds there.
    let mut held = 0;
    for _ in 0..300 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        held = tc.jobs()[0].next_segment;
        if held > 30 {
            break;
        }
    }
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    let jobs = tc.jobs();
    assert_eq!(jobs.len(), 1, "paused, not stopped");
    assert!(
        jobs[0].next_segment <= held + 2,
        "{} vs {held}",
        jobs[0].next_segment
    );
    // The player catches up: the same encode goes on.
    for n in 1..=25 {
        tc.segment(&stream, "p", n).await.unwrap();
    }
    let mut resumed = false;
    for _ in 0..300 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let jobs = tc.jobs();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].start_segment, 0, "no new encode");
        if jobs[0].next_segment > held + 10 {
            resumed = true;
            break;
        }
    }
    assert!(resumed);
    tc.stop_owner("p");
}

/// A paused encode holds a slot; a new viewer needing one gets it.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_encode_gives_its_slot_to_a_new_viewer() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let make = |name: &str, secs: &str| {
        let input = tmp.path().join(name);
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=320x180:rate=24")
            .args(["-f", "lavfi", "-i", "sine=frequency=440"])
            .args(["-t", secs, "-c:v", "libx264", "-preset", "ultrafast"])
            .args(["-c:a", "aac"])
            .arg(&input)
            .status()
            .unwrap();
        assert!(ok.success());
        input
    };
    let long = make("long.mkv", "300");
    let other = make("other.mkv", "30");
    let mut sp = spec(long, SegmentContainer::Ts);
    sp.layout = Layout::new(300.0, Some(24.0), 3.0);
    let config = Transcoding {
        max_cpu_jobs: 1,
        ..cpu_config()
    };
    let hw = jf_transcode::detect(Path::new("ffmpeg"), &config).await;
    let tc = Transcoder::new("ffmpeg".into(), tmp.path().join("cache"), hw, config);
    let first = Stream::new(sp);
    tc.segment(&first, "a", 0).await.unwrap();
    // Wait until it has run ahead and paused.
    for _ in 0..300 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if tc.jobs()[0].next_segment > 31 {
            break;
        }
    }
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    // Its player is still watching, from segments already made.
    tc.segment(&first, "a", 2).await.unwrap();
    let mut sp = spec(other, SegmentContainer::Ts);
    sp.layout = Layout::new(30.0, Some(24.0), 3.0);
    let second = Stream::new(sp);
    let got = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tc.segment(&second, "b", 0),
    )
    .await;
    assert!(got.is_ok_and(|r| r.is_ok()), "the second viewer waited");
    tc.stop_owner("a");
    tc.stop_owner("b");
}
