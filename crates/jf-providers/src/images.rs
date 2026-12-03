//! Downloading artwork once into a local store.
//!
//! Each image is saved under `root/<xx>/<md5 of url>.<ext>`, where `xx` is
//! the hash's first two characters, so no directory holds more than a few
//! thousand files. A URL already on disk is not downloaded again. Files
//! are written to a temporary name and renamed into place, so a crash
//! never leaves half an image behind.

use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use tokio::io::AsyncWriteExt;

use crate::ProviderError;
use crate::http::{Http, Limit};

/// Largest image accepted. Original-size TMDB backdrops are a few MB.
const MAX_BYTES: usize = 25 * 1024 * 1024;

/// An image on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredImage {
    pub path: PathBuf,
    pub width: Option<i32>,
    pub height: Option<i32>,
}

/// Where downloaded images live. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ImageStore {
    http: Http,
    root: PathBuf,
}

impl ImageStore {
    #[must_use]
    pub fn new(http: Http, root: impl Into<PathBuf>) -> Self {
        Self {
            http,
            root: root.into(),
        }
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where `url` is (or would be) stored, without its extension.
    fn stem(&self, url: &str) -> PathBuf {
        let hash = format!("{:x}", Md5::digest(url.as_bytes()));
        self.root.join(&hash[..2]).join(hash)
    }

    /// The stored copy of `url`, if there is one.
    async fn existing(&self, url: &str) -> Option<PathBuf> {
        let stem = self.stem(url);
        for ext in EXTENSIONS {
            let p = stem.with_extension(ext);
            if tokio::fs::try_exists(&p).await.unwrap_or(false) {
                return Some(p);
            }
        }
        None
    }

    /// Download `url` unless it is already stored. `None` when the server
    /// has no such image (404).
    ///
    /// # Errors
    /// On network errors, if the response isn't an image, is too large, or
    /// can't be written.
    pub async fn fetch(&self, url: &str) -> Result<Option<StoredImage>, ProviderError> {
        if let Some(path) = self.existing(url).await {
            let dims = dimensions_of_file(&path).await;
            return Ok(Some(StoredImage {
                path,
                width: dims.map(|d| d.0),
                height: dims.map(|d| d.1),
            }));
        }
        let Some(mut resp) = self.http.send(Limit::IMAGES, |c| c.get(url)).await? else {
            return Ok(None);
        };
        let bad = |reason: String| ProviderError::BadImage {
            url: url.to_owned(),
            reason,
        };
        if resp.content_length().is_some_and(|l| l > MAX_BYTES as u64) {
            return Err(bad("too large".to_owned()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| ProviderError::Http(e.without_url()))?
        {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BYTES {
                return Err(bad("too large".to_owned()));
            }
        }
        // Trust the bytes, not the Content-Type header.
        let ext = sniff(&body).ok_or_else(|| bad("not a JPEG, PNG, WebP or GIF".to_owned()))?;
        let dims = imagesize::blob_size(&body)
            .ok()
            .and_then(|d| Some((i32::try_from(d.width).ok()?, i32::try_from(d.height).ok()?)));

        let path = self.stem(url).with_extension(ext);
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let tmp = path.with_extension(format!("{ext}.part{}", std::process::id()));
        let mut f = tokio::fs::File::create(&tmp).await?;
        f.write_all(&body).await?;
        f.sync_all().await?;
        drop(f);
        if let Err(e) = tokio::fs::rename(&tmp, &path).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e.into());
        }
        Ok(Some(StoredImage {
            path,
            width: dims.map(|d| d.0),
            height: dims.map(|d| d.1),
        }))
    }
}

const EXTENSIONS: [&str; 4] = ["jpg", "png", "webp", "gif"];

/// The file type from its first bytes.
fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some("webp")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("gif")
    } else {
        None
    }
}

async fn dimensions_of_file(path: &Path) -> Option<(i32, i32)> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || imagesize::size(path).ok())
        .await
        .ok()
        .flatten()
        .and_then(|d| Some((i32::try_from(d.width).ok()?, i32::try_from(d.height).ok()?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_types() {
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(sniff(b"<html>"), None);
    }
}
