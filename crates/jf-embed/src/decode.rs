//! Decoding the parts of a track the model hears, with ffmpeg.

use std::path::Path;
use std::process::Stdio;

use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::frontend::SAMPLE_RATE;

/// Seconds heard per window.
pub const WINDOW_SECS: f64 = 10.0;

/// Where to listen in a track of `duration` seconds: three 10 s windows at
/// a quarter, half and three quarters through, or the whole track when
/// it's short.
#[must_use]
pub fn windows(duration: Option<f64>) -> Vec<(f64, f64)> {
    match duration {
        Some(d) if d > 3.0 * WINDOW_SECS + 10.0 => [0.25, 0.5, 0.75]
            .iter()
            .map(|f| (d * f - WINDOW_SECS / 2.0, WINDOW_SECS))
            .collect(),
        Some(d) => vec![(0.0, d.max(1.0))],
        // Unknown length: from 30 s in, which a track of any length has
        // or ffmpeg just returns less.
        None => vec![(30.0, WINDOW_SECS), (60.0, WINDOW_SECS)],
    }
}

/// Decode `secs` seconds from `start` as 16 kHz mono f32.
pub async fn decode(
    ffmpeg: &Path,
    path: &Path,
    start: f64,
    secs: f64,
) -> std::io::Result<Vec<f32>> {
    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-v", "error", "-ss"])
        .arg(format!("{start:.3}"))
        .arg("-t")
        .arg(format!("{secs:.3}"))
        .arg("-i")
        .arg(path)
        .args(["-vn", "-ac", "1", "-ar"])
        .arg(SAMPLE_RATE.to_string())
        .args(["-f", "f32le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut bytes = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        out.read_to_end(&mut bytes).await?;
    }
    let status = child.wait().await?;
    if !status.success() && bytes.is_empty() {
        return Err(std::io::Error::other(format!(
            "ffmpeg exited with {status}"
        )));
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_spread_through_long_tracks() {
        let w = windows(Some(240.0));
        assert_eq!(w, vec![(55.0, 10.0), (115.0, 10.0), (175.0, 10.0)]);
        assert_eq!(windows(Some(20.0)), vec![(0.0, 20.0)]);
        assert_eq!(windows(None).len(), 2);
    }
}
