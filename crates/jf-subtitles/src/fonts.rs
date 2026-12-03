//! Fonts attached to Matroska files, which ASS subtitles need to look
//! right, both when a client renders them and when they are burned in.

use std::io;
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use serde::Deserialize;

/// One attachment in a media file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// The stream index in the file.
    pub index: i32,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub codec: Option<String>,
}

#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    streams: Vec<ProbeStream>,
}

#[derive(Deserialize)]
struct ProbeStream {
    index: i32,
    codec_name: Option<String>,
    #[serde(default)]
    tags: std::collections::HashMap<String, String>,
}

/// List a file's attachments with ffprobe.
///
/// # Errors
/// If ffprobe can't be run or fails.
pub async fn attachments(ffprobe: &Path, media: &Path) -> io::Result<Vec<Attachment>> {
    let out = tokio::process::Command::new(ffprobe)
        .args(["-v", "error", "-select_streams", "t", "-show_entries"])
        .arg("stream=index,codec_name:stream_tags=filename,mimetype")
        .args(["-of", "json"])
        .arg(media)
        .kill_on_drop(true)
        .output()
        .await?;
    if !out.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        ));
    }
    let probe: Probe = serde_json::from_slice(&out.stdout).map_err(io::Error::other)?;
    Ok(probe
        .streams
        .into_iter()
        .map(|s| {
            let tag = |k: &str| {
                s.tags
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(k))
                    .map(|(_, v)| v.clone())
            };
            Attachment {
                index: s.index,
                file_name: tag("filename"),
                mime_type: tag("mimetype"),
                codec: s.codec_name,
            }
        })
        .collect())
}

/// Whether an attachment is a font.
#[must_use]
pub fn is_font(a: &Attachment) -> bool {
    let mime = a
        .mime_type
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let name = a
        .file_name
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    mime.contains("font")
        || mime.contains("truetype")
        || mime.contains("opentype")
        || [".ttf", ".otf", ".ttc", ".woff", ".woff2"]
            .iter()
            .any(|e| name.ends_with(e))
        || matches!(a.codec.as_deref(), Some("ttf" | "otf"))
}

/// A file name that stays inside its folder.
fn safe_name(a: &Attachment) -> String {
    let base = a
        .file_name
        .as_deref()
        .and_then(|n| Path::new(n).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "._- ".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim_start_matches('.');
    if clean.is_empty() {
        format!("attachment-{}.ttf", a.index)
    } else {
        format!("{}-{clean}", a.index)
    }
}

/// A folder holding the fonts attached to `media`, extracted once and
/// cached under `cache_dir/attachments`, or `None` if it has none. Pass it
/// to ffmpeg's `subtitles` filter as `fontsdir`.
///
/// # Errors
/// If ffprobe or ffmpeg can't be run, or the cache can't be written.
pub async fn fonts_dir(
    ffmpeg: &Path,
    ffprobe: &Path,
    cache_dir: &Path,
    media: &Path,
) -> io::Result<Option<PathBuf>> {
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
    let dir = cache_dir.join("attachments").join(&key[..2]).join(&key);
    let done = dir.join(".done");
    if tokio::fs::try_exists(&done).await.unwrap_or(false) {
        return Ok(has_files(&dir).await.then_some(dir));
    }

    let fonts: Vec<Attachment> = attachments(ffprobe, media)
        .await?
        .into_iter()
        .filter(is_font)
        .collect();
    tokio::fs::create_dir_all(&dir).await?;
    if !fonts.is_empty() {
        let mut cmd = tokio::process::Command::new(ffmpeg);
        cmd.args(["-nostdin", "-v", "error", "-y"]);
        for a in &fonts {
            cmd.arg(format!("-dump_attachment:{}", a.index))
                .arg(dir.join(safe_name(a)));
        }
        // ffmpeg dumps attachments while opening the input; the null
        // output with no streams then ends at once.
        cmd.arg("-i")
            .arg(media)
            .args(["-t", "0", "-f", "null", "-"])
            .kill_on_drop(true);
        let out = cmd.output().await?;
        if !has_files(&dir).await {
            return Err(io::Error::other(format!(
                "extracting fonts: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
    }
    tokio::fs::write(&done, b"").await?;
    Ok(has_files(&dir).await.then_some(dir))
}

async fn has_files(dir: &Path) -> bool {
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
        return false;
    };
    while let Ok(Some(e)) = rd.next_entry().await {
        if !e.file_name().to_string_lossy().starts_with('.') {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_in_the_folder() {
        let a = Attachment {
            index: 4,
            file_name: Some("../../etc/passwd".into()),
            mime_type: Some("font/ttf".into()),
            codec: None,
        };
        assert_eq!(safe_name(&a), "4-passwd");
        let b = Attachment {
            index: 5,
            file_name: Some("..".into()),
            ..a.clone()
        };
        assert_eq!(safe_name(&b), "attachment-5.ttf");
        assert!(is_font(&a));
        assert!(!is_font(&Attachment {
            index: 1,
            file_name: Some("cover.jpg".into()),
            mime_type: Some("image/jpeg".into()),
            codec: Some("mjpeg".into()),
        }));
    }

    #[tokio::test]
    async fn dumps_attached_fonts() {
        let ok = std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !ok {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let font = dir.path().join("My Font.ttf");
        std::fs::write(&font, b"not really a font").unwrap();
        let mkv = dir.path().join("a.mkv");
        let st = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=black:s=32x32:d=1",
                "-c:v",
                "mpeg4",
            ])
            .arg("-attach")
            .arg(&font)
            .args(["-metadata:s:t", "mimetype=application/x-truetype-font"])
            .arg(&mkv)
            .status()
            .unwrap();
        assert!(st.success());
        let cache = dir.path().join("cache");
        let got = fonts_dir(Path::new("ffmpeg"), Path::new("ffprobe"), &cache, &mkv)
            .await
            .unwrap()
            .expect("a fonts folder");
        let names: Vec<String> = std::fs::read_dir(&got)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.'))
            .collect();
        assert_eq!(names, vec!["1-My Font.ttf".to_owned()]);
        // Cached the second time; a file without fonts gives None.
        assert!(
            fonts_dir(Path::new("ffmpeg"), Path::new("ffprobe"), &cache, &mkv)
                .await
                .unwrap()
                .is_some()
        );
        let plain = dir.path().join("b.mkv");
        std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=black:s=32x32:d=1",
                "-c:v",
                "mpeg4",
            ])
            .arg(&plain)
            .status()
            .unwrap();
        assert!(
            fonts_dir(Path::new("ffmpeg"), Path::new("ffprobe"), &cache, &plain)
                .await
                .unwrap()
                .is_none()
        );
    }
}
