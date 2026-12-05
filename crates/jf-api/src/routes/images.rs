//! Item images, resized to what the client asks for and cached on disk,
//! and the image editor's uploads, deletes and reordering.
//!
//! Posters on disk are often 2000×3000; a card needs 300×450. Each size is
//! made once and kept under `cache_dir/images`, keyed by the source file's
//! path and modification time, so a changed poster gets new copies. The
//! same goes for the effects clients ask for: `Blur`, `BackgroundColor`,
//! `ForegroundLayer`, and the `PercentPlayed` and `UnplayedCount`
//! indicators, drawn as Jellyfin's Skia encoder draws them.

use std::path::{Path as FsPath, PathBuf};
use std::sync::LazyLock;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{ItemQuery, NewImage, StoredImage};
use md5::{Digest, Md5};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::auth::Admin;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::image_tag;
use crate::query::Q;
use crate::state::AppState;

/// Decoding a large image takes ~100 MB and tens of milliseconds; cap how
/// many run at once.
static RESIZE_PERMITS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(4));

/// Largest upload accepted, base64-encoded (about 30 MB of image).
const MAX_UPLOAD: usize = 40 * 1024 * 1024;

pub fn router() -> Router<AppState> {
    // Images are fetched by <img> tags without auth headers, as upstream
    // allows. Changing them needs an administrator.
    let mut r = Router::new()
        .route("/items/{id}/images", get(list_images))
        .route(
            "/items/{id}/images/{kind}",
            get(image).post(upload).delete(delete),
        )
        .route(
            "/items/{id}/images/{kind}/{index}",
            get(image_at).post(upload_at).delete(delete_at),
        )
        .route("/items/{id}/images/{kind}/{index}/index", post(reorder))
        .route(
            "/items/{id}/images/{kind}/{index}/{tag}/{format}/{max_width}/{max_height}/{percent_played}/{unplayed_count}",
            get(image_legacy),
        )
        .route(
            "/artists/{name}/images/{kind}/{index}",
            get(|s: State<AppState>, Path((n, k, i)): Path<(String, String, i64)>, q: Q| {
                by_name(s, ItemKind::MusicArtist, n, k, i, q)
            }),
        );
    for (prefix, kind) in [
        ("genres", ItemKind::Genre),
        ("musicgenres", ItemKind::MusicGenre),
        ("persons", ItemKind::Person),
        ("studios", ItemKind::Studio),
    ] {
        r = r
            .route(
                &format!("/{prefix}/{{name}}/images/{{kind}}"),
                get(
                    move |s: State<AppState>, Path((n, k)): Path<(String, String)>, q: Q| {
                        let i = q.int("ImageIndex").unwrap_or(0);
                        by_name(s, kind, n, k, i, q)
                    },
                ),
            )
            .route(
                &format!("/{prefix}/{{name}}/images/{{kind}}/{{index}}"),
                get(
                    move |s: State<AppState>,
                          Path((n, k, i)): Path<(String, String, i64)>,
                          q: Q| { by_name(s, kind, n, k, i, q) },
                ),
            );
    }
    r.layer(DefaultBodyLimit::max(MAX_UPLOAD))
}

/// `primary` → `Primary`, `backdrop` → `Backdrop` (paths arrive
/// lowercased).
pub(crate) fn image_type(kind: &str) -> Option<&'static str> {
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
    let mut images = s.db.item_images(id).await?;
    // Chapter pictures too, as upstream lists them.
    let chapters = match s.db.item(id).await? {
        Some(item) => crate::item_dto::media_info(&item).map_or(0, |m| m.chapters.len()),
        None => 0,
    };
    for n in 0..i64::try_from(chapters).unwrap_or(0) {
        if let Some(img) = chapter_image(&s, id, n).await {
            images.push(img);
        }
    }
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
    let want = Want::from_query(&q);
    serve(&s, id, &kind, q.int("ImageIndex").unwrap_or(0), want, &q).await
}

async fn image_at(
    State(s): State<AppState>,
    Path((id, kind, index)): Path<(JfId, String, i64)>,
    q: Q,
) -> ApiResult<Response> {
    let want = Want::from_query(&q);
    serve(&s, id, &kind, index, want, &q).await
}

/// The old URL form with size, format and indicators in the path. The
/// query can still add effects and a quality.
#[allow(clippy::type_complexity)]
async fn image_legacy(
    State(s): State<AppState>,
    Path((id, kind, index, _tag, format, max_w, max_h, pp, uc)): Path<(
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
    let mut want = Want::from_query(&q);
    want.max_w = Some(max_w).filter(|&n| n > 0);
    want.max_h = Some(max_h).filter(|&n| n > 0);
    want.format = OutFormat::parse(&format).or(want.format);
    want.set_indicators(pp.parse().ok(), uc.parse().ok());
    serve(&s, id, &kind, index, want, &q).await
}

/// `/Artists/{name}/Images/...` and the other by-name forms: the images of
/// the artist, genre, studio or person with that name.
async fn by_name(
    State(s): State<AppState>,
    kind: ItemKind,
    name: String,
    image_kind: String,
    index: i64,
    q: Q,
) -> ApiResult<Response> {
    let mut id = jf_db::name_id(kind, &name);
    if s.db.item(id).await?.is_none() && kind != ItemKind::Person {
        // A folder or tag item of that name (artists, music genres).
        let (found, _) =
            s.db.query_items(&ItemQuery {
                recursive: true,
                include_kinds: vec![kind],
                search_term: Some(name.clone()),
                ..ItemQuery::default()
            })
            .await?;
        if let Some(i) = found
            .into_iter()
            .find(|i| i.name.to_lowercase() == name.to_lowercase())
        {
            id = i.id;
        }
    }
    let want = Want::from_query(&q);
    serve(&s, id, &image_kind, index, want, &q).await
}

/// What the client asked the image to be.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Want {
    max_w: Option<u32>,
    max_h: Option<u32>,
    quality: u8,
    format: Option<OutFormat>,
    /// Gaussian blur sigma, in output pixels.
    blur: Option<u32>,
    /// Painted behind the image (shows through transparency), RGBA.
    background: Option<[u8; 4]>,
    /// Darken the image to this opacity (Jellyfin's `ForegroundLayer`).
    foreground: Option<f32>,
    /// A progress bar along the bottom, in percent.
    percent_played: Option<f64>,
    /// A count bubble in the top-right corner.
    unplayed_count: Option<u32>,
}

/// An encoding a client can ask for with `Format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutFormat {
    Jpg,
    Png,
    Webp,
}

impl OutFormat {
    /// Jellyfin's `ImageFormat` names. BMP, GIF and SVG output aren't
    /// offered; those requests get the default encoding.
    fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => Some(Self::Jpg),
            "png" => Some(Self::Png),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }

    fn mime(self) -> &'static str {
        match self {
            Self::Jpg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
        }
    }

    fn ext(self) -> &'static str {
        match self {
            Self::Jpg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
        }
    }
}

impl Want {
    fn from_query(q: &Q) -> Self {
        let pick = |a: &str, b: &str, c: &str| {
            q.int::<u32>(a)
                .or_else(|| q.int(b))
                .or_else(|| q.int(c))
                .filter(|&n| n > 0)
        };
        let mut w = Self {
            max_w: pick("MaxWidth", "FillWidth", "Width"),
            max_h: pick("MaxHeight", "FillHeight", "Height"),
            quality: q.int("Quality").unwrap_or(90).clamp(1, 100),
            format: q.str("Format").and_then(OutFormat::parse),
            blur: q.int::<u32>("Blur").filter(|&b| b > 0).map(|b| b.min(250)),
            background: q.str("BackgroundColor").and_then(parse_color),
            foreground: q.str("ForegroundLayer").map(|f| {
                // Skia's encoder: a number is the opacity, anything else 0.4.
                f.trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|o| o.is_finite())
                    .map_or(0.4, |o| o.clamp(0.0, 1.0))
            }),
            percent_played: None,
            unplayed_count: None,
        };
        w.set_indicators(q.int("PercentPlayed"), q.int("UnplayedCount"));
        w
    }

    /// Jellyfin's rules: a percentage outside (0, 100) is none, a
    /// percentage hides the count, and a count of 0 is none.
    fn set_indicators(&mut self, percent: Option<f64>, unplayed: Option<i64>) {
        self.percent_played = percent.filter(|p| *p > 0.0 && *p < 100.0);
        self.unplayed_count = if self.percent_played.is_some() {
            None
        } else {
            unplayed
                .filter(|&n| n > 0)
                .and_then(|n| u32::try_from(n).ok())
        };
    }

    fn has_effects(self) -> bool {
        self.blur.is_some()
            || self.background.is_some()
            || self.foreground.is_some()
            || self.percent_played.is_some()
            || self.unplayed_count.is_some()
    }

    fn effects(self) -> crate::image_effects::Effects {
        crate::image_effects::Effects {
            blur: self.blur,
            background: self.background,
            foreground: self.foreground,
            percent_played: self.percent_played,
            unplayed_count: self.unplayed_count,
        }
    }

    /// The file as it is, with no work to do.
    fn is_original(self, source: Option<OutFormat>) -> bool {
        self.max_w.is_none()
            && self.max_h.is_none()
            && !self.has_effects()
            && (self.format.is_none() || self.format == source)
    }
}

/// Skia's `SKColor.Parse`: `#RGB`, `#ARGB`, `#RRGGBB` or `#AARRGGBB`, the
/// `#` optional. Returned as RGBA.
fn parse_color(s: &str) -> Option<[u8; 4]> {
    let h = s.trim().trim_start_matches('#');
    if !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let nib = |i: usize| u8::from_str_radix(&h[i..=i], 16).ok().map(|v| v * 17);
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    match h.len() {
        3 => Some([nib(0)?, nib(1)?, nib(2)?, 255]),
        4 => Some([nib(1)?, nib(2)?, nib(3)?, nib(0)?]),
        6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
        8 => Some([byte(2)?, byte(4)?, byte(6)?, byte(0)?]),
        _ => None,
    }
}

async fn serve(
    state: &AppState,
    id: JfId,
    kind: &str,
    index: i64,
    want: Want,
    q: &Q,
) -> ApiResult<Response> {
    let kind = image_type(kind).ok_or(ApiError::NotFound)?;
    let mut found = state
        .db
        .item_images(id)
        .await?
        .into_iter()
        .find(|i| i.image_type == kind && i.idx == index);
    // People, genres and studios keep theirs by name id.
    if found.is_none() {
        found = state
            .db
            .name_images(id)
            .await?
            .into_iter()
            .find(|i| i.image_type == kind && i.idx == index);
    }
    let img = match found {
        Some(i) => i,
        None if kind == "Primary" && index == 0 => {
            person_photo(state, id).await?.ok_or(ApiError::NotFound)?
        }
        None if kind == "Chapter" => chapter_image(state, id, index)
            .await
            .ok_or(ApiError::NotFound)?,
        None => return Err(ApiError::NotFound),
    };
    send_image(state, img, want, q).await
}

/// Send a stored image as the query asks for it. User profile pictures
/// come through here too.
pub(crate) async fn serve_image(state: &AppState, img: StoredImage, q: &Q) -> ApiResult<Response> {
    send_image(state, img, Want::from_query(q), q).await
}

async fn send_image(state: &AppState, img: StoredImage, want: Want, q: &Q) -> ApiResult<Response> {
    let cache_root = state.config.cache_dir.join("images");
    let source = OutFormat::parse(ext_of(&img.path).as_deref().unwrap_or("jpg"));
    let png = mime_of(&img.path) == "image/png";
    let out = want
        .format
        .unwrap_or(if png { OutFormat::Png } else { OutFormat::Jpg });
    let original = want.is_original(source);
    let cached = cache_path(&cache_root, &img, want, out);
    let needs_resize = !original && !tokio::fs::try_exists(&cached).await.unwrap_or(false);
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
            if original {
                let bytes = std::fs::read(&img.path).map_err(|e| e.to_string())?;
                return Ok((bytes, mime_of(&img.path)));
            }
            resized(&img, want, &cached, out)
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

/// A chapter's picture, made by the Extract Chapter Images task.
pub(crate) async fn chapter_image(state: &AppState, id: JfId, index: i64) -> Option<StoredImage> {
    let path = crate::library_jobs::chapter_image_path(state, id, usize::try_from(index).ok()?);
    let m = tokio::fs::metadata(&path).await.ok()?;
    let modified: chrono::DateTime<chrono::Utc> = m.modified().ok()?.into();
    Some(StoredImage {
        image_type: "Chapter".to_owned(),
        idx: index,
        path: path.to_string_lossy().into_owned(),
        width: None,
        height: None,
        blurhash: None,
        modified_at: modified.to_rfc3339(),
        source: "chapter".to_owned(),
    })
}

/// A person's photo: one stored for them, else the one a metadata service
/// named when crediting them (downloaded once into the image store).
async fn person_photo(state: &AppState, id: JfId) -> ApiResult<Option<StoredImage>> {
    let Some((ItemKind::Person, name)) = crate::routes::names::lookup(state, id).await? else {
        return Ok(None);
    };
    let Some(url) = state.db.person_image_url(&name).await? else {
        return Ok(None);
    };
    let Some(providers) = state.refresher.providers() else {
        return Ok(None);
    };
    match providers.images.fetch(&url).await {
        Ok(Some(stored)) => Ok(Some(StoredImage {
            image_type: "Primary".to_owned(),
            idx: 0,
            path: stored.path.to_string_lossy().into_owned(),
            width: stored.width,
            height: stored.height,
            blurhash: None,
            modified_at: String::new(),
            source: "remote".to_owned(),
        })),
        Ok(None) => Ok(None),
        Err(e) => {
            tracing::debug!(%url, error = %e, "person photo unavailable");
            Ok(None)
        }
    }
}

/// `POST /Items/{id}/Images/{type}`: the body is the image, base64-encoded
/// (raw bytes are accepted too). Types that allow several (backdrops) get
/// it added; others have it replace the current one.
async fn upload(
    State(s): State<AppState>,
    _: Admin,
    Path((id, kind)): Path<(JfId, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    save_upload(&s, id, &kind, &headers, &body).await
}

/// `POST /Items/{id}/Images/{type}/{index}`: as upstream, the index is
/// ignored.
async fn upload_at(
    State(s): State<AppState>,
    _: Admin,
    Path((id, kind, _index)): Path<(JfId, String, i64)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    save_upload(&s, id, &kind, &headers, &body).await
}

async fn save_upload(
    s: &AppState,
    id: JfId,
    kind: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> ApiResult<StatusCode> {
    let item = s.db.item(id).await?.ok_or(ApiError::NotFound)?;
    let kind = image_type(kind).ok_or_else(|| ApiError::BadRequest("unknown image type".into()))?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !content_type
        .trim()
        .to_ascii_lowercase()
        .starts_with("image/")
    {
        return Err(ApiError::BadRequest("Incorrect ContentType.".into()));
    }
    let bytes = decode_upload(body)
        .ok_or_else(|| ApiError::BadRequest("not a JPEG, PNG, WebP or GIF image".into()))?;
    let ext = sniff(&bytes)
        .ok_or_else(|| ApiError::BadRequest("not a JPEG, PNG, WebP or GIF image".into()))?;
    // Decode it all now: a truncated file would otherwise replace good
    // artwork with one that can't be shown.
    let decoded = {
        let bytes = bytes.clone();
        tokio::task::spawn_blocking(move || {
            image::load_from_memory(&bytes).map(|i| (i.width(), i.height()))
        })
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
    };
    let dims = decoded
        .map_err(|e| ApiError::BadRequest(format!("unreadable image: {e}")))
        .map(|(w, h)| Some((i32::try_from(w).ok()?, i32::try_from(h).ok()?)))?;
    let dir = s.config.image_dir().join("user").join(id.to_n());
    let path = dir.join(format!(
        "{}-{}.{ext}",
        kind.to_ascii_lowercase(),
        uuid::Uuid::new_v4().simple()
    ));
    write_file(&path, &bytes)
        .await
        .map_err(|e| ApiError::Internal(format!("saving image: {e}")))?;
    let replaced =
        s.db.add_image(
            id,
            &NewImage {
                image_type: kind.to_owned(),
                path: path.to_string_lossy().into_owned(),
                width: dims.map(|d| d.0),
                height: dims.map(|d| d.1),
                source: "user".to_owned(),
            },
        )
        .await?;
    for old in replaced {
        // Earlier uploads are ours to remove; a poster next to the media
        // stays on disk (a rescan lists it after the upload).
        if old.source == "user" {
            remove_file(&old.path).await;
        }
    }
    changed(s, &item).await;
    Ok(StatusCode::NO_CONTENT)
}

/// The upload's image bytes: base64 as Jellyfin Web sends it, or the raw
/// file.
fn decode_upload(body: &[u8]) -> Option<Vec<u8>> {
    if sniff(body).is_some() {
        return Some(body.to_vec());
    }
    let text: Vec<u8> = body
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    // A data URL's prefix, if a client left it on.
    let text = match text.iter().position(|&b| b == b',') {
        Some(i) if text.starts_with(b"data:") => &text[i + 1..],
        _ => &text[..],
    };
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .ok()
        .filter(|b| sniff(b).is_some())
}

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

/// Write then rename, so a reader never sees half a file.
async fn write_file(path: &FsPath, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let tmp = path.with_extension("part");
    tokio::fs::write(&tmp, bytes).await?;
    tokio::fs::rename(&tmp, path).await
}

async fn remove_file(path: &str) {
    if let Err(e) = tokio::fs::remove_file(path).await
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%path, error = %e, "could not delete image file");
    }
}

/// `DELETE /Items/{id}/Images/{type}?imageIndex=`.
async fn delete(
    State(s): State<AppState>,
    _: Admin,
    Path((id, kind)): Path<(JfId, String)>,
    q: Q,
) -> ApiResult<StatusCode> {
    remove(&s, id, &kind, q.int("ImageIndex").unwrap_or(0)).await
}

async fn delete_at(
    State(s): State<AppState>,
    _: Admin,
    Path((id, kind, index)): Path<(JfId, String, i64)>,
) -> ApiResult<StatusCode> {
    remove(&s, id, &kind, index).await
}

/// Remove an image, and its file as Jellyfin does: uploads, copies
/// imported from Jellyfin, and art next to the media (otherwise the next
/// scan would bring it back). Downloads in the shared image store stay, as
/// another item may use the same file.
async fn remove(s: &AppState, id: JfId, kind: &str, index: i64) -> ApiResult<StatusCode> {
    let item = s.db.item(id).await?.ok_or(ApiError::NotFound)?;
    let Some(kind) = image_type(kind) else {
        return Ok(StatusCode::NO_CONTENT);
    };
    if let Some(gone) = s.db.delete_image(id, kind, index).await? {
        if matches!(
            gone.source.as_str(),
            "user" | "imported" | "local" | crate::library_images::SOURCE
        ) {
            remove_file(&gone.path).await;
        }
        changed(s, &item).await;
        // A library tile left without a picture gets a made one, as
        // upstream's next refresh would give it.
        if kind == "Primary" {
            crate::library_images::remake(s, id).await;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /Items/{id}/Images/{type}/{index}/Index?newIndex=`: swap two
/// backdrops (or screenshots).
async fn reorder(
    State(s): State<AppState>,
    _: Admin,
    Path((id, kind, index)): Path<(JfId, String, i64)>,
    q: Q,
) -> ApiResult<StatusCode> {
    let item = s.db.item(id).await?.ok_or(ApiError::NotFound)?;
    let new_index: i64 = q
        .int("NewIndex")
        .ok_or_else(|| ApiError::BadRequest("newIndex is required".into()))?;
    let kind =
        image_type(&kind).ok_or_else(|| ApiError::BadRequest("unknown image type".into()))?;
    if !jf_db::allows_multiple(kind) {
        return Err(ApiError::BadRequest(
            "The change index operation is only applicable to backdrops and screen shots".into(),
        ));
    }
    if s.db.swap_images(id, kind, index, new_index).await? {
        changed(&s, &item).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Tell clients the item changed, so they fetch its new image tags.
async fn changed(s: &AppState, item: &jf_db::Item) {
    if let Some(lib) = item.library_id {
        s.hub.library_changed(lib, &[], &[item.id], &[]).await;
    }
}

fn ext_of(path: &str) -> Option<String> {
    FsPath::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

fn mime_of(path: &str) -> &'static str {
    match ext_of(path).as_deref() {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        _ => "image/jpeg",
    }
}

fn cache_path(root: &FsPath, img: &StoredImage, want: Want, out: OutFormat) -> PathBuf {
    let mut h = Md5::new();
    h.update(img.path.as_bytes());
    h.update(img.modified_at.as_bytes());
    h.update(format!("{want:?}").as_bytes());
    let key = format!("{:x}", h.finalize());
    root.join(&key[..2]).join(format!("{key}.{}", out.ext()))
}

/// A resized copy, from the cache or made now. Unless the client asks for
/// a format, PNGs stay PNG to keep logos' transparency and everything else
/// becomes JPEG.
fn resized(
    img: &StoredImage,
    want: Want,
    cached: &FsPath,
    out_format: OutFormat,
) -> Result<(Vec<u8>, &'static str), String> {
    let mime = out_format.mime();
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
    let mut out = if (tw, th) == (w, h) {
        src
    } else {
        src.resize_exact(tw, th, image::imageops::FilterType::Triangle)
    };
    if want.has_effects() {
        out = image::DynamicImage::ImageRgba8(crate::image_effects::apply(out, want.effects()));
    }
    let mut bytes = Vec::new();
    match out_format {
        OutFormat::Png => out
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .map_err(|e| e.to_string())?,
        OutFormat::Webp => {
            let rgba = out.to_rgba8();
            image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
                .encode(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| e.to_string())?;
        }
        OutFormat::Jpg => {
            let rgb = out.to_rgb8();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, want.quality)
                .encode_image(&rgb)
                .map_err(|e| e.to_string())?;
        }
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
    fn colors_parse_like_skia() {
        assert_eq!(parse_color("#fff"), Some([255, 255, 255, 255]));
        assert_eq!(parse_color("000000"), Some([0, 0, 0, 255]));
        assert_eq!(parse_color("#80102030"), Some([0x10, 0x20, 0x30, 0x80]));
        assert_eq!(parse_color("#8123"), Some([0x11, 0x22, 0x33, 0x88]));
        assert_eq!(parse_color("red"), None);
    }

    #[test]
    fn indicators_follow_jellyfin_rules() {
        let w = Want::from_query(&Q::parse("PercentPlayed=40&UnplayedCount=3"));
        assert_eq!((w.percent_played, w.unplayed_count), (Some(40.0), None));
        let w = Want::from_query(&Q::parse("PercentPlayed=100&UnplayedCount=3"));
        assert_eq!((w.percent_played, w.unplayed_count), (None, Some(3)));
        let w = Want::from_query(&Q::parse("unplayedCount=0"));
        assert!(w.is_original(Some(OutFormat::Jpg)));
        let w = Want::from_query(&Q::parse("format=Png"));
        assert!(w.is_original(Some(OutFormat::Png)));
        assert!(!w.is_original(Some(OutFormat::Jpg)));
    }

    #[test]
    fn uploads_decode_base64_and_raw() {
        let png = b"\x89PNG\r\n\x1a\nrest-of-file".to_vec();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        assert_eq!(decode_upload(b64.as_bytes()), Some(png.clone()));
        assert_eq!(
            decode_upload(format!("data:image/png;base64,{b64}\n").as_bytes()),
            Some(png.clone())
        );
        assert_eq!(decode_upload(&png), Some(png));
        assert_eq!(decode_upload(b"aGVsbG8="), None);
        // BMP can't be decoded here, so it isn't taken.
        assert_eq!(
            decode_upload(&[
                b'B', b'M', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0
            ]),
            None
        );
    }

    #[test]
    fn image_types_ignore_case() {
        assert_eq!(image_type("primary"), Some("Primary"));
        assert_eq!(image_type("BACKDROP"), Some("Backdrop"));
        assert_eq!(image_type("poster"), None);
    }
}
