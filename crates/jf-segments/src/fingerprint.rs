//! Audio fingerprints from ffmpeg's chromaprint muxer.

use std::path::{Path, PathBuf};
use std::time::Duration;

use md5::{Digest, Md5};

/// Seconds of audio per fingerprint point (chromaprint's default
/// algorithm at 11025 Hz).
pub const SECONDS_PER_POINT: f64 = 0.1238;

/// Errors fingerprinting a file.
#[derive(Debug, thiserror::Error)]
pub enum FingerprintError {
    #[error("running ffmpeg: {0}")]
    Io(#[from] std::io::Error),
    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),
    #[error("fingerprinting timed out")]
    Timeout,
}

/// Which part of the file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// Seconds from the start of the file.
    pub start: f64,
    pub length: f64,
}

/// Fingerprints audio with ffmpeg at low priority, caching results.
#[derive(Clone)]
pub struct Fingerprinter {
    ffmpeg: PathBuf,
    cache: Option<PathBuf>,
    nice: bool,
}

impl Fingerprinter {
    /// `cache_dir` is the server's cache directory (`None` for no cache).
    #[must_use]
    pub fn new(ffmpeg: impl Into<PathBuf>, cache_dir: Option<&Path>) -> Self {
        Self {
            ffmpeg: ffmpeg.into(),
            cache: cache_dir.map(|d| d.join("fingerprints")),
            // `nice` keeps analysis behind live transcodes on the CPU.
            nice: std::process::Command::new("nice")
                .arg("true")
                .status()
                .is_ok_and(|s| s.success()),
        }
    }

    fn cache_path(&self, media: &Path, w: Window) -> Option<PathBuf> {
        let dir = self.cache.as_ref()?;
        let meta = std::fs::metadata(media).ok()?;
        let modified = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        let key = format!(
            "{:x}",
            Md5::digest(
                format!(
                    "{}|{}|{modified}|{:.3}|{:.3}",
                    media.display(),
                    meta.len(),
                    w.start,
                    w.length
                )
                .as_bytes()
            )
        );
        Some(dir.join(&key[..2]).join(format!("{key}.fp")))
    }

    /// The fingerprint of the first audio track over `w`.
    ///
    /// # Errors
    /// If ffmpeg can't be run, fails, or takes over ten minutes.
    pub async fn fingerprint(&self, media: &Path, w: Window) -> Result<Vec<u32>, FingerprintError> {
        let cached = self.cache_path(media, w);
        if let Some(p) = &cached
            && let Ok(bytes) = tokio::fs::read(p).await
        {
            return Ok(from_bytes(&bytes));
        }
        // Some audio tracks don't decode (damaged or unusual E-AC-3, for
        // one): try the file's next audio tracks before giving up.
        let mut first_error = None;
        let mut out = None;
        for track in 0..3 {
            let o = self.run(media, w, track).await?;
            if o.status.success() {
                out = Some(o);
                break;
            }
            let err = String::from_utf8_lossy(&o.stderr).trim().to_owned();
            let no_track = err.contains("matches no streams");
            if first_error.is_none() && !no_track {
                first_error = Some(err);
            }
            if no_track {
                break;
            }
        }
        let Some(out) = out else {
            // Only the last line: the rest is ffmpeg's decoder chatter.
            let err = first_error.unwrap_or_default();
            let last = err.lines().last().unwrap_or_default().to_owned();
            return Err(FingerprintError::Ffmpeg(last));
        };
        if let Some(p) = &cached {
            if let Some(dir) = p.parent() {
                let _ = tokio::fs::create_dir_all(dir).await;
            }
            let _ = tokio::fs::write(p, &out.stdout).await;
        }
        Ok(from_bytes(&out.stdout))
    }

    async fn run(
        &self,
        media: &Path,
        w: Window,
        track: u32,
    ) -> Result<std::process::Output, FingerprintError> {
        let mut cmd = if self.nice {
            let mut c = tokio::process::Command::new("nice");
            c.args(["-n", "19"]).arg(&self.ffmpeg);
            c
        } else {
            tokio::process::Command::new(&self.ffmpeg)
        };
        cmd.args(["-hide_banner", "-nostdin", "-v", "error", "-threads", "1"])
            .args(["-ss", &format!("{:.3}", w.start.max(0.0))])
            .args(["-t", &format!("{:.3}", w.length)])
            .arg("-i")
            .arg(media)
            .args([
                "-map",
                &format!("0:a:{track}"),
                "-ac",
                "2",
                "-f",
                "chromaprint",
                "-fp_format",
                "raw",
                "-",
            ])
            .kill_on_drop(true);
        Ok(tokio::time::timeout(Duration::from_secs(600), cmd.output())
            .await
            .map_err(|_| FingerprintError::Timeout)??)
    }
}

fn from_bytes(b: &[u8]) -> Vec<u32> {
    let (words, _) = b.as_chunks::<4>();
    words.iter().map(|c| u32::from_le_bytes(*c)).collect()
}
