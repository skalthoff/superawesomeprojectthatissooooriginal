//! Audio embeddings: a vector per track that says how it sounds (timbre,
//! tempo, instrumentation, style), so recommendations can find music that
//! sounds alike even when nobody has played it.
//!
//! The model is Discogs-EffNet from the Music Technology Group (UPF),
//! trained on 400 Discogs styles: it gives a 1280-number embedding and
//! style activations. It runs through OpenVINO, on kenmore's Arc A380, from
//! three 10-second windows per track.
//!
//! - [`frontend`]: Essentia-compatible log-mel input,
//! - [`decode`]: ffmpeg to 16 kHz mono,
//! - [`infer`]: the model.

pub mod decode;
pub mod frontend;
pub mod infer;

use std::path::Path;

pub use infer::{Embedder, InferError, OpenVinoEmbedder, Output};

/// The model this crate expects, as published by the MTG.
pub const MODEL_FILE: &str = "discogs-effnet-bsdynamic-1.onnx";
pub const MODEL_URL: &str = "https://essentia.upf.edu/models/feature-extractors/discogs-effnet/discogs-effnet-bsdynamic-1.onnx";
/// Its metadata: the 400 style names, in output order.
pub const LABELS_FILE: &str = "discogs-effnet-bsdynamic-1.json";
pub const LABELS_URL: &str = "https://essentia.upf.edu/models/feature-extractors/discogs-effnet/discogs-effnet-bsdynamic-1.json";

/// Why a track couldn't be analysed.
#[derive(Debug, thiserror::Error)]
pub enum EmbedError {
    #[error("decoding: {0}")]
    Decode(#[from] std::io::Error),
    #[error("no audio decoded")]
    Silent,
    #[error(transparent)]
    Infer(#[from] InferError),
    #[error("downloading the model: {0}")]
    Download(String),
}

/// The model input for a track: patches from each listening window.
pub async fn track_patches(
    ffmpeg: &Path,
    path: &Path,
    duration_secs: Option<f64>,
    frontend: &frontend::Frontend,
) -> Result<Vec<f32>, EmbedError> {
    let mut patches = Vec::new();
    for (start, secs) in decode::windows(duration_secs) {
        let samples = decode::decode(ffmpeg, path, start, secs).await?;
        let frames = frontend.frames(&samples);
        patches.extend(frontend::Frontend::patches(&frames));
    }
    if patches.is_empty() {
        return Err(EmbedError::Silent);
    }
    Ok(patches)
}

/// The model and its style names in `dir`, downloading them from the MTG
/// the first time (about 18 MB).
pub async fn ensure_model(dir: &Path) -> Result<(std::path::PathBuf, Vec<String>), EmbedError> {
    tokio::fs::create_dir_all(dir).await?;
    let model = dir.join(MODEL_FILE);
    let labels = dir.join(LABELS_FILE);
    for (path, url) in [(&model, MODEL_URL), (&labels, LABELS_URL)] {
        if tokio::fs::metadata(path).await.is_ok() {
            continue;
        }
        tracing::info!(url, "downloading the audio analysis model");
        let bytes = reqwest::get(url)
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| EmbedError::Download(e.to_string()))?
            .bytes()
            .await
            .map_err(|e| EmbedError::Download(e.to_string()))?;
        // Written whole, then renamed: a cut-off download is never mistaken
        // for the model.
        let part = path.with_extension("part");
        tokio::fs::write(&part, &bytes).await?;
        tokio::fs::rename(&part, path).await?;
    }
    let json = tokio::fs::read_to_string(&labels).await?;
    Ok((model, style_labels(&json)))
}

/// Whether the model's top style for a track agrees with the file's genre
/// tags: a Discogs style is `Genre---Style`, and either half may appear in
/// the tags (`Electronic`, `Ambient`). `None` when the track has no tags.
#[must_use]
pub fn style_agrees(styles: &[f32], labels: &[String], genres: &[String]) -> Option<bool> {
    if genres.is_empty() || labels.len() != styles.len() {
        return None;
    }
    let top = styles
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))?
        .0;
    let label = labels[top].to_lowercase();
    let (genre, style) = label.split_once("---").unwrap_or((&label, &label));
    Some(genres.iter().any(|g| {
        let g = g.to_lowercase();
        g.contains(genre) || genre.contains(&g) || g.contains(style) || style.contains(&g)
    }))
}

/// Pack a vector as stored in `item_features.vector`.
#[must_use]
pub fn to_le_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Read the style names from the model's metadata JSON (`classes`).
#[must_use]
pub fn style_labels(json: &str) -> Vec<String> {
    // A tiny scan instead of a JSON dependency: the list is
    // `"classes": ["Blues---Boogie Woogie", ...]`.
    let Some(start) = json.find("\"classes\"") else {
        return Vec::new();
    };
    let rest = &json[start..];
    let (Some(open), Some(close)) = (rest.find('['), rest.find(']')) else {
        return Vec::new();
    };
    rest[open + 1..close]
        .split("\",")
        .map(|s| {
            s.trim()
                .trim_matches('"')
                .replace("\\u00e9", "é")
                .to_owned()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_check_matches_either_half() {
        let labels: Vec<String> = ["Electronic---Ambient", "Rock---Shoegaze"]
            .map(String::from)
            .to_vec();
        let tags = |t: &[&str]| t.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            style_agrees(&[0.9, 0.1], &labels, &tags(&["Ambient"])),
            Some(true)
        );
        assert_eq!(
            style_agrees(&[0.9, 0.1], &labels, &tags(&["Electronica"])),
            Some(true)
        );
        assert_eq!(
            style_agrees(&[0.1, 0.9], &labels, &tags(&["Jazz"])),
            Some(false)
        );
        assert_eq!(style_agrees(&[0.1, 0.9], &labels, &[]), None);
    }

    #[test]
    fn reads_style_labels() {
        let json = r#"{"name": "x", "classes": ["Blues---Boogie Woogie", "Electronic---Ambient",
            "Rock---Shoegaze"], "other": [1]}"#;
        assert_eq!(
            style_labels(json),
            [
                "Blues---Boogie Woogie",
                "Electronic---Ambient",
                "Rock---Shoegaze"
            ]
        );
    }
}
