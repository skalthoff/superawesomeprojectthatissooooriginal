//! A tiny media library generated with ffmpeg: two movies, a series with two
//! episodes, and a tagged album with cover art and lyrics. Small enough to
//! build in a second or two, real enough for ffprobe and for Jellyfin itself.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, bail};

/// Folder names under the fixture root, one per library.
pub const MOVIES: &str = "movies";
pub const TV: &str = "tv";
pub const MUSIC: &str = "music";

/// Build the library under `root`. Files that already exist are kept, so a
/// shared directory is only generated once.
pub fn generate(root: &Path, ffmpeg: &Path) -> anyhow::Result<()> {
    let movie = |name: &str, ext: &str| -> PathBuf {
        root.join(MOVIES).join(name).join(format!("{name}.{ext}"))
    };
    video(ffmpeg, &movie("Night Watch (2019)", "mkv"), 8, true)?;
    image(
        ffmpeg,
        &root.join(MOVIES).join("Night Watch (2019)/poster.jpg"),
        "0x2b4c7e",
    )?;
    video(ffmpeg, &movie("Second Feature (2021)", "mp4"), 6, false)?;

    let show = root.join(TV).join("Test Show (2020)");
    for ep in 1..=2 {
        video(
            ffmpeg,
            &show.join(format!("Season 01/Test Show S01E{ep:02}.mkv")),
            6,
            false,
        )?;
    }
    image(ffmpeg, &show.join("poster.jpg"), "0x7e2b4c")?;

    let album = root
        .join(MUSIC)
        .join("Test Artist")
        .join("Test Album (2021)");
    for (n, title) in [(1, "First Song"), (2, "Second Song")] {
        let file = album.join(format!("{n:02} - {title}.flac"));
        audio(ffmpeg, &file, n, title)?;
    }
    image(ffmpeg, &album.join("cover.jpg"), "0x4c7e2b")?;
    write_if_missing(
        &album.join("01 - First Song.lrc"),
        "[ti:First Song]\n[ar:Test Artist]\n[00:00.50]First line\n[00:02.00]Second line\n",
    )?;
    Ok(())
}

fn write_if_missing(path: &Path, text: &str) -> anyhow::Result<()> {
    if !path.exists() {
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        std::fs::write(path, text)?;
    }
    Ok(())
}

fn run(ffmpeg: &Path, out: &Path, args: &[&str]) -> anyhow::Result<()> {
    if out.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(out.parent().unwrap_or(Path::new(".")))?;
    // Write to a temporary name so an interrupted run leaves no half file.
    let tmp = out.with_extension(format!(
        "part.{}",
        out.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    let output = Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(&tmp)
        .output()
        .with_context(|| format!("running {}", ffmpeg.display()))?;
    if !output.status.success() {
        bail!(
            "ffmpeg failed for {}: {}",
            out.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::rename(&tmp, out)?;
    Ok(())
}

fn video(ffmpeg: &Path, out: &Path, secs: u32, with_subs: bool) -> anyhow::Result<()> {
    let dur = secs.to_string();
    let srt;
    let mut args: Vec<&str> = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=24",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
    ];
    if with_subs {
        srt = out.with_extension("fixture.srt");
        write_if_missing(
            &srt,
            "1\n00:00:01,000 --> 00:00:03,000\nHello there.\n\n2\n00:00:04,000 --> 00:00:06,000\nGeneral Kenobi.\n",
        )?;
        args.extend(["-i", srt.to_str().unwrap_or_default()]);
    }
    args.extend(["-t", &dur, "-map", "0:v", "-map", "1:a"]);
    if with_subs {
        args.extend([
            "-map",
            "2:s",
            "-c:s",
            "srt",
            "-metadata:s:s:0",
            "language=eng",
        ]);
    }
    args.extend([
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "48",
        "-c:a",
        "aac",
        "-b:a",
        "64k",
        "-metadata:s:a:0",
        "language=eng",
    ]);
    if out.extension().is_some_and(|e| e == "mp4") {
        args.extend(["-movflags", "+faststart"]);
    }
    run(ffmpeg, out, &args)?;
    if with_subs {
        // Jellyfin would pick the helper .srt up as an external track.
        let _ = std::fs::remove_file(out.with_extension("fixture.srt"));
    }
    Ok(())
}

fn audio(ffmpeg: &Path, out: &Path, track: u32, title: &str) -> anyhow::Result<()> {
    let freq = format!("sine=frequency={}:sample_rate=44100", 330 + track * 110);
    let tags = [
        format!("title={title}"),
        "artist=Test Artist".to_owned(),
        "album_artist=Test Artist".to_owned(),
        "album=Test Album".to_owned(),
        format!("track={track}/2"),
        "disc=1".to_owned(),
        "date=2021".to_owned(),
        "genre=Electronic".to_owned(),
    ];
    let mut args: Vec<&str> = vec!["-f", "lavfi", "-i", &freq, "-t", "5", "-c:a", "flac"];
    for t in &tags {
        args.extend(["-metadata", t]);
    }
    run(ffmpeg, out, &args)
}

fn image(ffmpeg: &Path, out: &Path, color: &str) -> anyhow::Result<()> {
    let src = format!("color=c={color}:size=300x450");
    run(
        ffmpeg,
        out,
        &["-f", "lavfi", "-i", &src, "-frames:v", "1", "-q:v", "4"],
    )
}
