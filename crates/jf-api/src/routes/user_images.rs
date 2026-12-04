//! User profile pictures: `/UserImage` and the older
//! `/Users/{id}/Images/{type}[/{index}]` forms.
//!
//! Upstream keeps one picture per user, whatever image type or index the
//! client names. Uploads are base64 in the body, with the image's type as
//! `Content-Type`, as Jellyfin Web sends them.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use base64::Engine;
use jf_core::id::JfId;
use jf_db::{StoredImage, User};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::state::AppState;

/// Phone photos are a few MB, and base64 adds a third.
const MAX_UPLOAD: usize = 32 * 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/userimage",
            get(get_mine).post(post_mine).delete(delete_mine),
        )
        .route(
            "/users/{id}/images/{kind}",
            get(get_by_path).post(post_by_path).delete(delete_by_path),
        )
        .route(
            "/users/{id}/images/{kind}/{index}",
            get(get_by_index)
                .post(post_by_index)
                .delete(delete_by_index),
        )
        .layer(DefaultBodyLimit::max(MAX_UPLOAD))
}

/// The cache tag for a user's picture (`PrimaryImageTag` in `UserDto`).
pub fn image_tag(user: &User) -> Option<String> {
    use md5::{Digest, Md5};
    let path = user.image_path.as_deref()?;
    let mut h = Md5::new();
    h.update(path.as_bytes());
    h.update(
        user.image_modified_at
            .map(|t| t.to_rfc3339())
            .unwrap_or_default()
            .as_bytes(),
    );
    Some(format!("{:x}", h.finalize()))
}

/// `?userId=`, or the caller.
fn named_or_me(q: &Q, auth: Option<&Authed>) -> ApiResult<JfId> {
    q.id("UserId")?
        .or_else(|| auth.and_then(Authed::user_id))
        .ok_or_else(|| ApiError::BadRequest("UserId is required".into()))
}

// ------------------------------------------------------------------ Read

/// Pictures show on the login screen, so reading one needs no sign-in.
async fn send(s: &AppState, id: JfId, q: &Q) -> ApiResult<Response> {
    let user = s.db.user_by_id(id).await?.ok_or(ApiError::NotFound)?;
    let path = user.image_path.clone().ok_or(ApiError::NotFound)?;
    let img = StoredImage {
        image_type: "Profile".into(),
        idx: 0,
        path,
        width: None,
        height: None,
        blurhash: None,
        modified_at: user
            .image_modified_at
            .map(|t| t.to_rfc3339())
            .unwrap_or_default(),
        source: "upload".into(),
    };
    crate::routes::images::serve_image(s, img, q).await
}

async fn get_mine(
    State(s): State<AppState>,
    auth: Result<Authed, ApiError>,
    q: Q,
) -> ApiResult<Response> {
    let id = named_or_me(&q, auth.as_ref().ok())?;
    send(&s, id, &q).await
}

async fn get_by_path(
    State(s): State<AppState>,
    Path((id, _kind)): Path<(JfId, String)>,
    q: Q,
) -> ApiResult<Response> {
    send(&s, id, &q).await
}

async fn get_by_index(
    State(s): State<AppState>,
    Path((id, _kind, _index)): Path<(JfId, String, String)>,
    q: Q,
) -> ApiResult<Response> {
    send(&s, id, &q).await
}

// ---------------------------------------------------------------- Upload

/// The file extension for an image `Content-Type`, as upstream accepts.
fn extension(headers: &HeaderMap) -> Option<&'static str> {
    let ct = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    let mime = ct.split(';').next()?.trim().to_ascii_lowercase();
    Some(match mime.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/bmp" => "bmp",
        _ => return None,
    })
}

/// The uploaded bytes: base64 as upstream expects, or the raw image some
/// clients send.
fn decode(body: &[u8]) -> ApiResult<Vec<u8>> {
    let text: Vec<u8> = body
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&text)
        .unwrap_or_else(|_| body.to_vec());
    if image::guess_format(&bytes).is_err() {
        return Err(ApiError::BadRequest("the body is not an image".into()));
    }
    Ok(bytes)
}

/// Where a user's picture lives.
fn image_file(s: &AppState, id: JfId, ext: &str) -> std::path::PathBuf {
    s.config
        .data_dir
        .join("users")
        .join(id.to_n())
        .join(format!("profile.{ext}"))
}

/// Remove a picture file we own (uploaded or copied in by the import).
async fn remove_owned(s: &AppState, path: &str) {
    if std::path::Path::new(path).starts_with(&s.config.data_dir) {
        let _ = tokio::fs::remove_file(path).await;
    }
}

async fn store(
    s: &AppState,
    auth: &Authed,
    id: JfId,
    headers: &HeaderMap,
    body: &[u8],
) -> ApiResult<StatusCode> {
    crate::policy::may_update_user(auth, id)?;
    s.db.user_by_id(id).await?.ok_or(ApiError::NotFound)?;
    let ext =
        extension(headers).ok_or_else(|| ApiError::BadRequest("Incorrect ContentType.".into()))?;
    let bytes = decode(body)?;
    let file = image_file(s, id, ext);
    if let Some(dir) = file.parent() {
        tokio::fs::create_dir_all(dir)
            .await
            .map_err(|e| ApiError::Internal(format!("creating {}: {e}", dir.display())))?;
    }
    // Write then rename, so a reader never sees half a file.
    let tmp = file.with_extension(format!("{ext}.tmp"));
    tokio::fs::write(&tmp, &bytes)
        .await
        .map_err(|e| ApiError::Internal(format!("saving the picture: {e}")))?;
    tokio::fs::rename(&tmp, &file)
        .await
        .map_err(|e| ApiError::Internal(format!("saving the picture: {e}")))?;
    let path = file.to_string_lossy().into_owned();
    if let Some(old) = s.db.set_user_image(id, Some(&path)).await?
        && old != path
    {
        remove_owned(s, &old).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn post_mine(
    State(s): State<AppState>,
    auth: Authed,
    q: Q,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let id = named_or_me(&q, Some(&auth))?;
    store(&s, &auth, id, &headers, &body).await
}

async fn post_by_path(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, _kind)): Path<(JfId, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    store(&s, &auth, id, &headers, &body).await
}

async fn post_by_index(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, _kind, _index)): Path<(JfId, String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    store(&s, &auth, id, &headers, &body).await
}

// ---------------------------------------------------------------- Delete

async fn clear(s: &AppState, auth: &Authed, id: JfId) -> ApiResult<StatusCode> {
    crate::policy::may_update_user(auth, id)?;
    s.db.user_by_id(id).await?.ok_or(ApiError::NotFound)?;
    if let Some(old) = s.db.set_user_image(id, None).await? {
        remove_owned(s, &old).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_mine(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<StatusCode> {
    let id = named_or_me(&q, Some(&auth))?;
    clear(&s, &auth, id).await
}

async fn delete_by_path(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, _kind)): Path<(JfId, String)>,
) -> ApiResult<StatusCode> {
    clear(&s, &auth, id).await
}

async fn delete_by_index(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, _kind, _index)): Path<(JfId, String, String)>,
) -> ApiResult<StatusCode> {
    clear(&s, &auth, id).await
}
