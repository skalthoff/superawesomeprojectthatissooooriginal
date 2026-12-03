//! Getting a subtitle track's contents: reading external files, and
//! pulling embedded tracks out of the media file with ffmpeg.
//!
//! Embedded tracks are extracted all at once, in one pass over the file,
//! and cached: reading a 40 GB remux off spinning disks once per track
//! would make every subtitle switch slow. The cache is keyed by the media
//! file's path, size and modification time, so a replaced file is
//! extracted again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use md5::{Digest, Md5};

use crate::SubtitleError;

/// A subtitle track's contents, ready to convert or serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// Text in `format` (`srt`, `vtt`, `ass` or `ssa`), already decoded to
    /// UTF-8.
    Text { text: String, format: String },
    /// A bitmap track (PGS `.sup`) for clients that draw it themselves.
    Binary { path: PathBuf, format: String },
}

/// Which track to load.
#[derive(Debug, Clone, Copy)]
pub enum Source<'a> {
    /// A subtitle file next to the video.
    External { path: &'a Path, codec: &'a str },
    /// Track `index` of `media`. `streams` lists every subtitle track in the
    /// file as `(index, codec)`, so they can all be extracted in one pass.
    Embedded {
        media: &'a Path,
        streams: &'a [(i32, String)],
        index: i32,
    },
}

/// The format an embedded track is extracted to, or `None` when it can
/// only be burned in (DVD, DVB and teletext bitmaps).
#[must_use]
pub fn extracted_format(codec: &str) -> Option<&'static str> {
    let c = codec.to_ascii_lowercase();
    match c.as_str() {
        "ass" => Some("ass"),
        "ssa" => Some("ssa"),
        "subrip" | "srt" => Some("srt"),
        "webvtt" => Some("vtt"),
        "dvbtxt" | "dvb_teletext" => None,
        _ if jf_core::media::is_pgs_subtitle(&c) => Some("sup"),
        _ if jf_core::media::is_text_subtitle(&c) => Some("srt"),
        _ => None,
    }
}

/// Whether ffmpeg can copy the track as-is (else it is converted to SRT).
fn copyable(codec: &str) -> bool {
    matches!(
        codec.to_ascii_lowercase().as_str(),
        "ass" | "ssa" | "subrip" | "srt" | "webvtt"
    ) || jf_core::media::is_pgs_subtitle(codec)
}

/// Reads and extracts subtitle tracks. Cheap to clone.
#[derive(Clone)]
pub struct Extractor {
    ffmpeg: PathBuf,
    root: PathBuf,
    timeout: Duration,
    locks: Arc<Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>>,
}

impl Extractor {
    /// `cache_dir` is the server's cache directory; extracted tracks go in
    /// its `subtitles` folder.
    #[must_use]
    pub fn new(ffmpeg: impl Into<PathBuf>, cache_dir: &Path) -> Self {
        Self {
            ffmpeg: ffmpeg.into(),
            root: cache_dir.join("subtitles"),
            // Upstream's default SubtitleExtractionTimeoutMinutes.
            timeout: Duration::from_secs(30 * 60),
            locks: Arc::default(),
        }
    }

    /// Load a track.
    ///
    /// # Errors
    /// If the file can't be read, the track can't be extracted, or ffmpeg
    /// fails.
    pub async fn load(&self, source: Source<'_>) -> Result<Loaded, SubtitleError> {
        match source {
            Source::External { path, codec } => self.external(path, codec).await,
            Source::Embedded {
                media,
                streams,
                index,
            } => self.embedded(media, streams, index).await,
        }
    }

    async fn external(&self, path: &Path, codec: &str) -> Result<Loaded, SubtitleError> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let format = crate::canonical_format(if ext.is_empty() { codec } else { &ext });
        if format == "sup" {
            return Ok(Loaded::Binary {
                path: path.to_owned(),
                format,
            });
        }
        if crate::parse::can_parse(&format) {
            let bytes = tokio::fs::read(path).await?;
            return Ok(Loaded::Text {
                text: crate::parse::decode(&bytes),
                format,
            });
        }
        if !jf_core::media::is_text_subtitle(codec) || format == "idx" {
            return Err(SubtitleError::UnsupportedFormat(format));
        }
        // SAMI, MicroDVD, TTML and friends: ffmpeg turns them into SRT.
        let dir = self.cache_dir_for(path).await?;
        let out = dir.join("external.srt");
        let lock = self.lock(&dir);
        let _guard = lock.lock().await;
        if !tokio::fs::try_exists(&out).await.unwrap_or(false) {
            let bytes = tokio::fs::read(path).await?;
            let mut args: Vec<String> =
                vec!["-nostdin".into(), "-v".into(), "error".into(), "-y".into()];
            if std::str::from_utf8(&bytes).is_err()
                && encoding_rs::Encoding::for_bom(&bytes).is_none()
            {
                let mut det = chardetng::EncodingDetector::new();
                det.feed(&bytes, true);
                args.extend(["-sub_charenc".into(), det.guess(None, true).name().into()]);
            }
            let tmp = dir.join("external.tmp.srt");
            args.extend([
                "-i".into(),
                path.to_string_lossy().into_owned(),
                "-c:s".into(),
                "srt".into(),
                tmp.to_string_lossy().into_owned(),
            ]);
            self.run(&args).await?;
            tokio::fs::rename(&tmp, &out).await?;
        }
        let bytes = tokio::fs::read(&out).await?;
        Ok(Loaded::Text {
            text: crate::parse::decode(&bytes),
            format: "srt".into(),
        })
    }

    async fn embedded(
        &self,
        media: &Path,
        streams: &[(i32, String)],
        index: i32,
    ) -> Result<Loaded, SubtitleError> {
        let codec = streams
            .iter()
            .find(|(i, _)| *i == index)
            .map(|(_, c)| c.as_str())
            .ok_or_else(|| {
                SubtitleError::UnsupportedFormat(format!("no subtitle track {index}"))
            })?;
        let format = extracted_format(codec)
            .ok_or_else(|| SubtitleError::UnsupportedFormat(codec.to_owned()))?;
        let dir = self.cache_dir_for(media).await?;
        let target = dir.join(format!("{index}.{format}"));

        let lock = self.lock(&dir);
        let guard = lock.lock().await;
        if !tokio::fs::try_exists(&target).await.unwrap_or(false) {
            // Everything not yet extracted, in one pass.
            let mut wanted = Vec::new();
            for (i, c) in streams {
                let Some(f) = extracted_format(c) else {
                    continue;
                };
                let out = dir.join(format!("{i}.{f}"));
                if !tokio::fs::try_exists(&out).await.unwrap_or(false) {
                    wanted.push((*i, c.clone(), f, out));
                }
            }
            let mut args: Vec<String> = vec![
                "-nostdin".into(),
                "-v".into(),
                "error".into(),
                "-y".into(),
                "-i".into(),
                media.to_string_lossy().into_owned(),
                "-copyts".into(),
            ];
            let mut temps = Vec::new();
            for (i, c, f, out) in &wanted {
                let tmp = dir.join(format!("{i}.tmp.{f}"));
                let muxer = match *f {
                    "ssa" => "ass",
                    "vtt" => "webvtt",
                    other => other,
                };
                args.extend([
                    "-map".into(),
                    format!("0:{i}"),
                    "-an".into(),
                    "-vn".into(),
                    "-c:s".into(),
                    if copyable(c) { "copy" } else { "srt" }.into(),
                    "-f".into(),
                    muxer.into(),
                    tmp.to_string_lossy().into_owned(),
                ]);
                temps.push((tmp, out.clone()));
            }
            let result = self.run(&args).await;
            for (tmp, out) in &temps {
                if result.is_ok() && tokio::fs::try_exists(tmp).await.unwrap_or(false) {
                    tokio::fs::rename(tmp, out).await?;
                } else {
                    let _ = tokio::fs::remove_file(tmp).await;
                }
            }
            result?;
        }
        drop(guard);

        if format == "sup" {
            return Ok(Loaded::Binary {
                path: target,
                format: "sup".into(),
            });
        }
        let bytes = tokio::fs::read(&target).await?;
        let mut text = crate::parse::decode(&bytes);
        if format == "ass" || format == "ssa" {
            // As upstream: Arial lacks many scripts; let the renderer fall
            // back to a font that has them.
            text = text.replace(",Arial,", ",Arial Unicode MS,");
        }
        Ok(Loaded::Text {
            text,
            format: format.to_owned(),
        })
    }

    /// The cache folder for a media file's current version.
    async fn cache_dir_for(&self, media: &Path) -> Result<PathBuf, SubtitleError> {
        let meta = tokio::fs::metadata(media).await?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let key = format!(
            "{:x}",
            Md5::digest(format!("{}|{}|{modified}", media.display(), meta.len()).as_bytes())
        );
        let dir = self.root.join(&key[..2]).join(&key);
        tokio::fs::create_dir_all(&dir).await?;
        Ok(dir)
    }

    fn lock(&self, dir: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self
            .locks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Forget locks nobody holds, so the map stays small.
        map.retain(|_, l| Arc::strong_count(l) > 1);
        map.entry(dir.to_owned()).or_default().clone()
    }

    async fn run(&self, args: &[String]) -> Result<(), SubtitleError> {
        let mut cmd = tokio::process::Command::new(&self.ffmpeg);
        cmd.args(args).kill_on_drop(true);
        tracing::debug!(ffmpeg = %self.ffmpeg.display(), ?args, "extracting subtitles");
        let out = tokio::time::timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| SubtitleError::Timeout)?
            .map_err(|e| {
                SubtitleError::Ffmpeg(format!("running {}: {e}", self.ffmpeg.display()))
            })?;
        if out.status.success() {
            Ok(())
        } else {
            Err(SubtitleError::Ffmpeg(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn have_ffmpeg() -> bool {
        std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[test]
    fn formats() {
        assert_eq!(extracted_format("subrip"), Some("srt"));
        assert_eq!(extracted_format("PGSSUB"), Some("sup"));
        assert_eq!(extracted_format("mov_text"), Some("srt"));
        assert_eq!(extracted_format("DVDSUB"), None);
        assert_eq!(extracted_format("DVBTXT"), None);
    }

    #[tokio::test]
    async fn external_files_are_decoded() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.srt");
        std::fs::write(&p, b"1\n00:00:01,000 --> 00:00:02,000\nCaf\xe9\n").unwrap();
        let x = Extractor::new("ffmpeg", dir.path());
        let got = x
            .load(Source::External {
                path: &p,
                codec: "subrip",
            })
            .await
            .unwrap();
        let Loaded::Text { text, format } = got else {
            panic!()
        };
        assert_eq!(format, "srt");
        assert!(text.contains("Café"));
    }

    #[tokio::test]
    async fn extracts_all_embedded_tracks_in_one_pass() {
        if !have_ffmpeg() {
            eprintln!("ffmpeg not installed; skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let srt = dir.path().join("in.srt");
        std::fs::write(&srt, "1\n00:00:00,500 --> 00:00:01,500\nHello\n").unwrap();
        let ass = dir.path().join("in.ass");
        std::fs::write(
            &ass,
            "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize\nStyle: Default,Arial,20\n\n\
             [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
             Dialogue: 0,0:00:00.20,0:00:01.00,Default,,0,0,0,,{\\i1}Styled{\\i0}\n",
        )
        .unwrap();
        let mkv = dir.path().join("movie.mkv");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=black:s=64x64:d=2",
            ])
            .arg("-i")
            .arg(&srt)
            .arg("-i")
            .arg(&ass)
            .args([
                "-map", "0", "-map", "1", "-map", "2", "-c:v", "mpeg4", "-c:s", "copy",
            ])
            .arg(&mkv)
            .status()
            .unwrap();
        assert!(status.success());

        let cache = dir.path().join("cache");
        let x = Extractor::new("ffmpeg", &cache);
        let streams = vec![(1, "subrip".to_owned()), (2, "ass".to_owned())];
        let Loaded::Text { text, format } = x
            .load(Source::Embedded {
                media: &mkv,
                streams: &streams,
                index: 1,
            })
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(format, "srt");
        let t = crate::parse::parse(&text, &format).unwrap();
        assert_eq!(t.cues[0].text, "Hello");
        assert_eq!(t.cues[0].start, 500 * crate::model::TICKS_PER_MS);

        // The ASS track came out in the same pass.
        let files: Vec<_> = walk(&cache);
        assert!(files.iter().any(|f| f.ends_with("2.ass")), "{files:?}");
        let Loaded::Text { text, format } = x
            .load(Source::Embedded {
                media: &mkv,
                streams: &streams,
                index: 2,
            })
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(format, "ass");
        assert!(text.contains("Arial Unicode MS"));
        assert_eq!(
            crate::parse::parse(&text, "ass").unwrap().cues[0].text,
            "<i>Styled</i>"
        );
    }

    fn walk(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                out.extend(walk(&e.path()));
            } else {
                out.push(e.path().display().to_string());
            }
        }
        out
    }
}
