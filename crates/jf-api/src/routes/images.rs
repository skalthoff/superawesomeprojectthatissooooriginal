//! Item images, resized to what the client asks for and cached on disk.
//!
//! Posters on disk are often 2000×3000; a card needs 300×450. Each size is
//! made once and kept under `cache_dir/images`, keyed by the source file's
//! path and modification time, so a changed poster gets new copies.

use std::path::{Path as FsPath, PathBuf};
use std::sync::LazyLock;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_db::StoredImage;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::error::{ApiError, ApiResult};
use crate::item_dto::image_tag;
use crate::query::Q;
use crate::state::AppState;

/// Decoding a large image takes ~100 MB and tens of milliseconds; cap how
/// many run at once.
static RESIZE_PERMITS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(4));

pub fn router() -> Router<AppState> {
    // Images are fetched by <img> tags without auth headers, as upstream
    // allows.
    Router::new()
        .route("/items/{id}/images", get(list_images))
        .route("/items/{id}/images/{kind}", get(image))
        .route("/items/{id}/images/{kind}/{index}", get(image_at))
        .route(
            "/items/{id}/images/{kind}/{index}/{tag}/{format}/{max_width}/{max_height}/{percent_played}/{unplayed_count}",
            get(image_legacy),
        )
}

/// `primary` → `Primary`, `backdrop` → `Backdrop` (paths arrive
/// lowercased).
fn image_type(kind: &str) -> Option<&'static str> {
    const TYPES: [&str; 12] = [
        "Primary",
        "Art",
        "Backdrop",
        "Banner",
        "Logo",
        "Thumb",
        "Disc",
        "Box",
        "Screenshot",
        "Menu",
        "Chapter",
        "BoxRear",
    ];
    TYPES.into_iter().find(|t| t.eq_ignore_ascii_case(kind))
}

async fn list_images(State(s): State<AppState>, Path(id): Path<JfId>) -> ApiResult<Json<Value>> {
    let images = s.db.item_images(id).await?;
    Ok(Json(
        images
            .iter()
            .map(|i| {
                json!({
                    "ImageType": i.image_type,
                    "ImageIndex": i.idx,
                    "ImageTag": image_tag(i),
                    "Path": i.path,
                    "Width": i.width,
                    "Height": i.height,
                    "BlurHash": i.blurhash,
                    "Size": std::fs::metadata(&i.path).map(|m| m.len()).unwrap_or(0),
                })
            })
            .collect(),
    ))
}

async fn image(
    State(s): State<AppState>,
    Path((id, kind)): Path<(JfId, String)>,
    q: Q,
) -> ApiResult<Response> {
    serve(&s, id, &kind, q.int("ImageIndex").unwrap_or(0), &q).await
}

async fn image_at(
    State(s): State<AppState>,
    Path((id, kind, index)): Path<(JfId, String, i64)>,
    q: Q,
) -> ApiResult<Response> {
    serve(&s, id, &kind, index, &q).await
}

#[allow(clippy::type_complexity)]
async fn image_legacy(
    State(s): State<AppState>,
    Path((id, kind, index, _tag, _format, max_w, max_h, _pp, _uc)): Path<(
        JfId,
        String,
        i64,
        String,
        String,
        u32,
        u32,
        String,
        String,
    )>,
    q: Q,
) -> ApiResult<Response> {
    let mut q = q;
    q = Q::parse(&format!(
        "maxWidth={max_w}&maxHeight={max_h}&quality={}",
        q.int::<u8>("Quality").unwrap_or(90)
    ));
    serve(&s, id, &kind, index, &q).await
}

/// What the client asked the image to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Want {
    max_w: Option<u32>,
    max_h: Option<u32>,
    quality: u8,
}

impl Want {
    fn from_query(q: &Q) -> Self {
        let pick = |a: &str, b: &str, c: &str| {
            q.int::<u32>(a)
                .or_else(|| q.int(b))
                .or_else(|| q.int(c))
                .filter(|&n| n > 0)
        };
        Self {
            max_w: pick("MaxWidth", "FillWidth", "Width"),
            max_h: pick("MaxHeight", "FillHeight", "Height"),
            quality: q.int("Quality").unwrap_or(90).clamp(1, 100),
        }
    }

    fn is_original(self) -> bool {
        self.max_w.is_none() && self.max_h.is_none()
    }
}

async fn serve(state: &AppState, id: JfId, kind: &str, index: i64, q: &Q) -> ApiResult<Response> {
    let kind = image_type(kind).ok_or(ApiError::NotFound)?;
    let img = state
        .db
        .item_images(id)
        .await?
        .into_iter()
        .find(|i| i.image_type == kind && i.idx == index)
        .ok_or(ApiError::NotFound)?;
    serve_image(state, img, q).await
}

/// Send a stored image, resized to what the query asks for. User profile
/// pictures come through here too.
pub(crate) async fn serve_image(state: &AppState, img: StoredImage, q: &Q) -> ApiResult<Response> {
    let want = Want::from_query(q);
    let cache_root = state.config.cache_dir.join("images");
    let png = mime_of(&img.path) == "image/png";
    let cached = cache_path(&cache_root, &img, want, png);
    let needs_resize =
        !want.is_original() && !tokio::fs::try_exists(&cached).await.unwrap_or(false);
    let _permit = if needs_resize {
        Some(
            RESIZE_PERMITS
                .acquire()
                .await
                .map_err(|e| ApiError::Internal(e.to_string()))?,
        )
    } else {
        None
    };
    let (bytes, mime) = tokio::task::spawn_blocking({
        let img = img.clone();
        move || -> Result<(Vec<u8>, &'static str), String> {
            if want.is_original() {
                let bytes = std::fs::read(&img.path).map_err(|e| e.to_string())?;
                return Ok((bytes, mime_of(&img.path)));
            }
            resized(&img, want, &cached, png)
        }
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .map_err(|e| {
        tracing::warn!(path = %img.path, error = %e, "image unavailable");
        ApiError::NotFound
    })?;
    let mut resp = Body::from(bytes).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    // A tagged URL changes when the image does, so it can be kept forever.
    let cache = if q.str("Tag").is_some() {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=3600"
    };
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    Ok(resp)
}

fn mime_of(path: &str) -> &'static str {
    match FsPath::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        _ => "image/jpeg",
    }
}

fn cache_path(root: &FsPath, img: &StoredImage, want: Want, png: bool) -> PathBuf {
    let mut h = Md5::new();
    h.update(img.path.as_bytes());
    h.update(img.modified_at.as_bytes());
    h.update(format!("{want:?}").as_bytes());
    let key = format!("{:x}", h.finalize());
    root.join(&key[..2])
        .join(format!("{key}.{}", if png { "png" } else { "jpg" }))
}

/// A resized copy, from the cache or made now.
/// PNGs stay PNG to keep logos' transparency; everything else becomes JPEG.
fn resized(
    img: &StoredImage,
    want: Want,
    cached: &FsPath,
    png: bool,
) -> Result<(Vec<u8>, &'static str), String> {
    let mime = if png { "image/png" } else { "image/jpeg" };
    if let Ok(bytes) = std::fs::read(cached) {
        return Ok((bytes, mime));
    }
    let src = image::ImageReader::open(&img.path)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    let (w, h) = (src.width(), src.height());
    let (tw, th) = fit(w, h, want.max_w, want.max_h);
    let out = if (tw, th) == (w, h) {
        src
    } else {
        src.resize_exact(tw, th, image::imageops::FilterType::Triangle)
    };
    let mut bytes = Vec::new();
    if png {
        out.write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .map_err(|e| e.to_string())?;
    } else {
        let rgb = out.to_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, want.quality)
            .encode_image(&rgb)
            .map_err(|e| e.to_string())?;
    }
    if let Some(dir) = cached.parent() {
        let _ = std::fs::create_dir_all(dir);
        // Write then rename, so a reader never sees half a file.
        let tmp = cached.with_extension(format!("{}.tmp", std::process::id()));
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, cached);
        }
    }
    Ok((bytes, mime))
}

/// The largest size within the bounds that keeps the aspect ratio, never
/// larger than the original.
fn fit(w: u32, h: u32, max_w: Option<u32>, max_h: Option<u32>) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (w, h);
    }
    let sw = max_w.map_or(f64::INFINITY, |m| f64::from(m) / f64::from(w));
    let sh = max_h.map_or(f64::INFINITY, |m| f64::from(m) / f64::from(h));
    let s = sw.min(sh).min(1.0);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "scaled down from u32 values, so in range"
    )]
    let scale = |n: u32| ((f64::from(n) * s).round() as u32).max(1);
    (scale(w), scale(h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_within_bounds_without_upscaling() {
        assert_eq!(fit(2000, 3000, Some(300), Some(450)), (300, 450));
        assert_eq!(fit(2000, 3000, None, Some(300)), (200, 300));
        assert_eq!(fit(200, 300, Some(1000), None), (200, 300));
        assert_eq!(fit(3840, 2160, Some(780), Some(780)), (780, 439));
    }

    #[test]
    fn image_types_ignore_case() {
        assert_eq!(image_type("primary"), Some("Primary"));
        assert_eq!(image_type("BACKDROP"), Some("Backdrop"));
        assert_eq!(image_type("poster"), None);
    }
}
