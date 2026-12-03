//! Playback: `PlaybackInfo`, direct streams with byte ranges, downloads
//! and subtitles.
//!
//! Until transcoding lands every source is offered for direct play and
//! direct stream; the file is served as it is on disk.

use std::path::PathBuf;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::{external_streams, media_info, media_sources};
use crate::query::Q;
use crate::routes::items::{viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/items/{id}/playbackinfo",
            get(playback_info).post(playback_info),
        )
        .route("/videos/{id}/{file}", get(video_file))
        .route("/items/{id}/download", get(download))
        .route(
            "/videos/{id}/{source}/subtitles/{index}/{file}",
            get(subtitle),
        )
        .route(
            "/videos/{id}/{source}/subtitles/{index}/{start}/{file}",
            get(subtitle_at),
        )
}

async fn playback_info(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let item = visible_item(&s, &v, id).await?;
    if item.kind.media_type().is_none() {
        return Err(ApiError::BadRequest("item is not playable".into()));
    }
    let mut sources = media_sources(&s, &item).await?;
    if let Some(ms) = q.str("MediaSourceId") {
        sources.retain(|src| src["Id"].as_str() == Some(ms));
    }
    let token = auth.client.token.clone().unwrap_or_default();
    for src in &mut sources {
        let sid = src["Id"].as_str().unwrap_or_default().to_owned();
        let container = src["Container"].as_str().unwrap_or("mkv").to_owned();
        src["DirectStreamUrl"] = format!(
            "/Videos/{sid}/stream.{container}?Static=true&mediaSourceId={sid}&api_key={token}"
        )
        .into();
        // Point text subtitles at our converter so browsers get WebVTT.
        if let Some(streams) = src["MediaStreams"].as_array_mut() {
            for st in streams {
                if st["Type"] == "Subtitle" && st["IsTextSubtitleStream"] == true {
                    let idx = st["Index"].as_i64().unwrap_or(0);
                    st["DeliveryMethod"] = "External".into();
                    st["DeliveryUrl"] =
                        format!("/Videos/{id}/{sid}/Subtitles/{idx}/0/Stream.vtt?api_key={token}")
                            .into();
                    st["IsExternalUrl"] = false.into();
                }
            }
        }
    }
    let play_session = format!(
        "{:x}",
        Md5::digest(format!("{id}{token}{}", chrono::Utc::now()).as_bytes())
    );
    Ok(Json(json!({
        "MediaSources": sources,
        "PlaySessionId": play_session,
    })))
}

/// The file behind a media source: the item, or one of its versions.
async fn source_path(
    s: &AppState,
    v: &crate::routes::items::Viewer,
    id: JfId,
    q: &Q,
) -> ApiResult<PathBuf> {
    let requested = visible_item(s, v, id).await?;
    let item = match q.id("MediaSourceId")? {
        Some(src) if src != id => {
            // Another version of the same movie, and nothing else.
            let other = visible_item(s, v, src).await?;
            let group = |i: &jf_db::Item| i.primary_version_id.unwrap_or(i.id);
            if group(&other) != group(&requested) {
                return Err(ApiError::NotFound);
            }
            other
        }
        _ => requested,
    };
    if item.kind.media_type().is_none() {
        return Err(ApiError::NotFound);
    }
    let path = item.path.ok_or(ApiError::NotFound)?;
    if item.video_type.as_deref().is_some_and(|t| t != "VideoFile") {
        // Disc folders can't be served as one file; they need a remux.
        return Err(ApiError::BadRequest(
            "disc folders need transcoding, which is not available yet".into(),
        ));
    }
    Ok(PathBuf::from(path))
}

fn content_type(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mp4" | "m4v") => "video/mp4",
        Some("mkv") => "video/x-matroska",
        Some("webm") => "video/webm",
        Some("avi") => "video/x-msvideo",
        Some("mov") => "video/quicktime",
        Some("ts" | "m2ts" | "mts") => "video/mp2t",
        Some("wmv") => "video/x-ms-wmv",
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("m4a" | "aac") => "audio/mp4",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        _ => "application/octet-stream",
    }
}

/// Serve a file with range, HEAD and conditional-request support.
async fn serve_file(path: PathBuf, req: Request, attachment: bool) -> ApiResult<Response> {
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Err(ApiError::NotFound);
    }
    let mime = content_type(&path);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download")
        .replace('"', "");
    let resp = ServeFile::new(&path)
        .oneshot(req)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let mut resp = resp.map(Body::new);
    let h = resp.headers_mut();
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if resp_is_success(h) {
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    }
    if attachment && let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\""))
    {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(resp)
}

/// Only real file bodies get the media type; errors keep theirs.
fn resp_is_success(h: &axum::http::HeaderMap) -> bool {
    h.contains_key(header::CONTENT_LENGTH) || h.contains_key(header::CONTENT_RANGE)
}

async fn video_file(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, file)): Path<(JfId, String)>,
    q: Q,
    req: Request,
) -> ApiResult<Response> {
    if !(file == "stream" || file.starts_with("stream.")) {
        return Err(ApiError::NotFound);
    }
    let v = viewer(&auth, None)?;
    let path = source_path(&s, &v, id, &q).await?;
    serve_file(path, req, false).await
}

async fn download(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
    req: Request,
) -> ApiResult<Response> {
    let v = viewer(&auth, None)?;
    let path = source_path(&s, &v, id, &q).await?;
    serve_file(path, req, true).await
}

async fn subtitle(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, source, index, file)): Path<(JfId, String, i32, String)>,
) -> ApiResult<Response> {
    subtitle_stream(&s, &auth, id, &source, index, &file).await
}

async fn subtitle_at(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, source, index, _start, file)): Path<(JfId, String, i32, i64, String)>,
) -> ApiResult<Response> {
    subtitle_stream(&s, &auth, id, &source, index, &file).await
}

/// A text subtitle in the format asked for (`Stream.vtt`, `Stream.srt`,
/// `Stream.ass`), converted by ffmpeg and cached.
async fn subtitle_stream(
    s: &AppState,
    auth: &Authed,
    id: JfId,
    source: &str,
    index: i32,
    file: &str,
) -> ApiResult<Response> {
    let v = viewer(auth, None)?;
    let source: JfId = source.parse().unwrap_or(id);
    let item = visible_item(s, &v, source).await?;
    if item.kind == ItemKind::CollectionFolder {
        return Err(ApiError::NotFound);
    }
    let format = file
        .rsplit_once('.')
        .map(|(_, f)| f.to_ascii_lowercase())
        .unwrap_or_else(|| "vtt".into());
    let (ff_format, mime) = match format.as_str() {
        "vtt" | "webvtt" => ("webvtt", "text/vtt; charset=utf-8"),
        "srt" | "subrip" => ("srt", "application/x-subrip; charset=utf-8"),
        "ass" | "ssa" => ("ass", "text/x-ssa; charset=utf-8"),
        _ => return Err(ApiError::BadRequest(format!("unsupported format {format}"))),
    };
    let video = item.path.clone().ok_or(ApiError::NotFound)?;
    let external = external_streams(&item).await;
    let embedded = media_info(&item)
        .map(|m| m.streams)
        .unwrap_or_default()
        .into_iter()
        .find(|st| st.index == index && st.kind == "Subtitle");
    // External files are numbered after the embedded streams; see
    // `media_source`.
    let (input, map): (String, Option<i32>) = if let Some(st) = embedded {
        if !st.is_text_subtitle_stream {
            return Err(ApiError::BadRequest(
                "image subtitles need burning in, which is not available yet".into(),
            ));
        }
        (video, Some(st.index))
    } else if let Some(st) = external.iter().find(|st| st.index == index) {
        (st.path.clone().ok_or(ApiError::NotFound)?, None)
    } else {
        return Err(ApiError::NotFound);
    };

    let modified = tokio::fs::metadata(&input)
        .await
        .and_then(|m| m.modified())
        .map(|t| format!("{t:?}"))
        .unwrap_or_default();
    let key = format!(
        "{:x}",
        Md5::digest(format!("{input}|{modified}|{map:?}|{ff_format}").as_bytes())
    );
    let cached = s
        .config
        .cache_dir
        .join("subtitles")
        .join(&key[..2])
        .join(format!("{key}.{ff_format}"));
    let bytes = if let Ok(b) = tokio::fs::read(&cached).await {
        b
    } else {
        let mut cmd = tokio::process::Command::new(&s.config.ffmpeg);
        cmd.args(["-v", "error", "-nostdin", "-i", &input]);
        if let Some(i) = map {
            cmd.args(["-map", &format!("0:{i}")]);
        }
        cmd.args(["-f", ff_format, "-"]);
        cmd.kill_on_drop(true);
        let out = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.output())
            .await
            .map_err(|_| ApiError::Internal("subtitle extraction timed out".into()))?
            .map_err(|e| ApiError::Internal(format!("running ffmpeg: {e}")))?;
        if !out.status.success() {
            return Err(ApiError::Internal(format!(
                "ffmpeg: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        if let Some(dir) = cached.parent() {
            let _ = tokio::fs::create_dir_all(dir).await;
            let _ = tokio::fs::write(&cached, &out.stdout).await;
        }
        out.stdout
    };
    let mut resp = Body::from(bytes).into_response();
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    Ok(resp)
}
