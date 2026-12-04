//! Measuring audio/video sync and continuity in HLS segments.
//!
//! The self-test clip carries sync marks: a white frame on the video and
//! the start of a beep on the audio, together, every [`MARK_EVERY`]
//! seconds. A segment is decoded with its own timestamps (`-copyts`), as a
//! player places it, and each flash is paired with the nearest beep onset:
//! the difference is the A/V offset a viewer would see. Packet spans give
//! the holes between segments, which players stall on.

use std::path::Path;

use tokio::process::Command;

/// Marks come every 24 frames of 24000/1001 video: 1.001 s.
pub const MARK_EVERY: f64 = 1.001;
/// The beep's length.
const BEEP: f64 = 0.1;

/// The lavfi video and audio sources for a clip with sync marks: `base`
/// is the video source (e.g. `testsrc2=...:rate=24000/1001`).
#[must_use]
pub fn marked_sources(base: &str) -> (String, String) {
    (
        format!("{base},drawbox=c=white:t=fill:enable='eq(mod(n\\,24)\\,0)'"),
        // Per sample: a filter's `enable` would only switch on whole
        // audio frames, 21 ms apart.
        format!("aevalsrc='if(lt(mod(t\\,{MARK_EVERY})\\,{BEEP})\\,sin(2*PI*1000*t)\\,0)':s=48000"),
    )
}

/// The marks found in one file, in its own timestamps (seconds).
#[derive(Debug, Default, Clone)]
pub struct Marks {
    pub flashes: Vec<f64>,
    pub beeps: Vec<f64>,
}

impl Marks {
    /// Each flash's offset to its beep (positive: audio late), for marks
    /// both found in the file.
    #[must_use]
    pub fn offsets(&self) -> Vec<f64> {
        self.flashes
            .iter()
            .filter_map(|f| {
                let b = self
                    .beeps
                    .iter()
                    .min_by(|x, y| (*x - f).abs().total_cmp(&(*y - f).abs()))?;
                // A beep half a mark away belongs to another flash.
                ((b - f).abs() < MARK_EVERY / 2.0).then_some(b - f)
            })
            .collect()
    }
}

/// Find the sync marks in `file` (a TS segment, or an fMP4 header plus
/// segment).
///
/// # Errors
/// When ffmpeg can't read the file.
pub async fn marks(ffmpeg: &Path, file: &Path) -> Result<Marks, String> {
    marks_with(ffmpeg, file, false).await
}

/// The A/V offsets in `file` as players place them. For fMP4 that is
/// both with and without its edit lists: MSE players (Firefox through
/// hls.js) ignore them.
///
/// # Errors
/// When ffmpeg can't read the file.
pub async fn offsets(ffmpeg: &Path, file: &Path) -> Result<Vec<f64>, String> {
    let mut o = marks_with(ffmpeg, file, false).await?.offsets();
    if file.extension().is_some_and(|e| e == "mp4") {
        o.extend(marks_with(ffmpeg, file, true).await?.offsets());
    }
    Ok(o)
}

async fn marks_with(ffmpeg: &Path, file: &Path, ignore_editlist: bool) -> Result<Marks, String> {
    let out = Command::new(ffmpeg)
        .args(["-hide_banner", "-nostdin", "-nostats", "-copyts"])
        .args(if ignore_editlist {
            &["-ignore_editlist", "1"][..]
        } else {
            &[][..]
        })
        .arg("-i")
        .arg(file)
        .args([
            "-filter_complex",
            "[0:v:0]signalstats,metadata=print:key=lavfi.signalstats.YAVG[v];\
             [0:a:0]silencedetect=n=-40dB:d=0.05[a]",
            "-map",
            "[v]",
            "-map",
            "[a]",
            "-f",
            "null",
            "-",
        ])
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    let log = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(log.lines().last().unwrap_or_default().to_owned());
    }
    Ok(parse_marks(&log))
}

fn parse_marks(log: &str) -> Marks {
    let mut frames: Vec<(f64, f64)> = Vec::new();
    let mut pts = None;
    let mut beeps = Vec::new();
    for l in log.lines() {
        if let Some(i) = l.find("pts_time:") {
            pts = l[i + 9..]
                .split_whitespace()
                .next()
                .and_then(|t| t.parse::<f64>().ok());
        } else if let Some(i) = l.find("lavfi.signalstats.YAVG=") {
            if let (Some(t), Ok(y)) = (pts.take(), l[i + 23..].trim().parse::<f64>()) {
                frames.push((t, y));
            }
        } else if let Some(i) = l.find("silence_end: ")
            && let Some(t) = l[i + 13..]
                .split_whitespace()
                .next()
                .and_then(|t| t.parse().ok())
        {
            beeps.push(t);
        }
    }
    // A flash is far brighter than the picture around it.
    let mut ys: Vec<f64> = frames.iter().map(|f| f.1).collect();
    ys.sort_by(f64::total_cmp);
    let median = ys.get(ys.len() / 2).copied().unwrap_or(0.0);
    let flashes = frames
        .iter()
        .filter(|(_, y)| *y > median + 50.0)
        .map(|(t, _)| *t)
        .collect();
    Marks { flashes, beeps }
}

/// Where a file's video and audio packets start and end (seconds).
#[derive(Debug, Default, Clone, Copy)]
pub struct Spans {
    pub video: Option<(f64, f64)>,
    pub audio: Option<(f64, f64)>,
    /// The longest hole between consecutive audio packets.
    pub audio_gap: f64,
}

/// The packet spans of `file`.
///
/// # Errors
/// When ffprobe can't read the file.
pub async fn spans(ffprobe: &Path, file: &Path) -> Result<Spans, String> {
    let out = Command::new(ffprobe)
        .args([
            "-v",
            "error",
            "-show_entries",
            "packet=codec_type,pts_time,duration_time",
            "-of",
            "csv=p=0",
        ])
        .arg(file)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(parse_spans(&String::from_utf8_lossy(&out.stdout)))
}

fn parse_spans(csv: &str) -> Spans {
    let mut s = Spans::default();
    let mut last_audio_end: Option<f64> = None;
    for l in csv.lines() {
        let mut f = l.split(',');
        let (Some(kind), Some(pts), dur) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        let Ok(pts) = pts.parse::<f64>() else {
            continue;
        };
        let end = pts + dur.and_then(|d| d.parse::<f64>().ok()).unwrap_or(0.0);
        if kind == "audio" {
            if let Some(prev) = last_audio_end {
                s.audio_gap = s.audio_gap.max(pts - prev);
            }
            last_audio_end = Some(end);
        }
        let span = match kind {
            "video" => &mut s.video,
            "audio" => &mut s.audio,
            _ => continue,
        };
        *span = Some(match *span {
            None => (pts, end),
            Some((a, b)) => (a.min(pts), b.max(end)),
        });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_pair_up() {
        let log = "\
[Parsed_metadata_1 @ 0x1] frame:0    pts:0       pts_time:10
[Parsed_metadata_1 @ 0x1] lavfi.signalstats.YAVG=230.5
[Parsed_metadata_1 @ 0x1] frame:1    pts:1       pts_time:10.0417
[Parsed_metadata_1 @ 0x1] lavfi.signalstats.YAVG=90.1
[Parsed_metadata_1 @ 0x1] frame:2    pts:2       pts_time:10.0834
[Parsed_metadata_1 @ 0x1] lavfi.signalstats.YAVG=91.0
[Parsed_metadata_1 @ 0x1] frame:2    pts:2       pts_time:10.1251
[Parsed_metadata_1 @ 0x1] lavfi.signalstats.YAVG=92.0
[Parsed_metadata_1 @ 0x1] frame:3    pts:3       pts_time:11.001
[Parsed_metadata_1 @ 0x1] lavfi.signalstats.YAVG=231.0
[silencedetect @ 0x2] silence_end: 11.024 | silence_duration: 0.8
";
        let m = parse_marks(log);
        assert_eq!(m.flashes, vec![10.0, 11.001]);
        let o = m.offsets();
        assert_eq!(o.len(), 1);
        assert!((o[0] - 0.023).abs() < 1e-9);
    }

    #[test]
    fn spans_cover_packets() {
        let s = parse_spans(
            "video,10.000000,0.041708\naudio,9.990000,0.021333\nvideo,10.041708,0.041708\naudio,10.011333,0.021333\n",
        );
        let (a, b) = s.video.unwrap();
        assert!((a - 10.0).abs() < 1e-9 && (b - 10.083416).abs() < 1e-9);
        let (a, b) = s.audio.unwrap();
        assert!((a - 9.99).abs() < 1e-9 && (b - 10.032666).abs() < 1e-9);
    }
}
