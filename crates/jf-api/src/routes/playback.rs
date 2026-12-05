//! Playback: `PlaybackInfo`, direct streams with byte ranges and
//! downloads. Subtitles are in `subtitles.rs`.
//!
//! `PlaybackInfo` decides per source, from the client's `DeviceProfile`,
//! whether it plays the file directly or gets an HLS `TranscodingUrl`
//! (served by `hls.rs`).

use std::path::PathBuf;

use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderValue, header};
use axum::response::Response;
use axum::routing::get;
use axum::{Json, Router};
use jf_core::id::JfId;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::media_sources;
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
        // Direct audio; `/Audio/{id}/universal` is the transcoder's.
        .route("/audio/{id}/{file}", get(video_file))
        .route("/items/{id}/download", get(download))
        .route("/items/{id}/file", get(download))
}

async fn playback_info(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let profiles = crate::routes::subtitles::profiles_from_body(&body);
    crate::policy::require_playback(&auth)?;
    let v = viewer(&auth, q.id("UserId")?)?;
    let item = visible_item(&s, &v, id).await?;
    if item.kind.media_type().is_none() {
        return Err(ApiError::BadRequest("item is not playable".into()));
    }
    let is_audio = item.kind == jf_core::item::ItemKind::Audio;
    // Not probed yet (the refresh hasn't got to it): probe it now, or the
    // client would be told to play a file it may not be able to decode.
    let item = if !is_audio
        && crate::item_dto::media_info(&item).is_none_or(|m| m.streams.is_empty())
        && probe_now(&s, item.id).await
    {
        s.db.item(item.id).await?.unwrap_or(item)
    } else {
        item
    };
    let mut sources = if is_audio {
        vec![crate::item_dto::audio_source(&item)]
    } else {
        media_sources(&s, &item).await?
    };
    // The version the viewer picked: in the query or, as Jellyfin Web
    // sends it for episodes, the body.
    let picked = q.str("MediaSourceId").map(str::to_owned).or_else(|| {
        serde_json::from_slice::<Value>(&body)
            .ok()?
            .get("MediaSourceId")?
            .as_str()
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
    });
    if let Some(ms) = picked {
        let ms = ms.replace('-', "");
        sources.retain(|src| {
            src["Id"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(&ms))
        });
    }
    // The user's starting tracks; the decision below uses them when the
    // client doesn't pick tracks itself.
    if !is_audio {
        let prefs = crate::stream_select::prefs_for(&s, v.user).await;
        let data = match v.user {
            Some(u) => s.db.user_data(u, &[item.id]).await?.remove(&item.id),
            None => None,
        };
        for src in &mut sources {
            crate::stream_select::apply(src, &prefs, data.as_ref());
        }
    }
    let token = auth.client.token.clone().unwrap_or_default();
    let play_session = format!(
        "{:x}",
        Md5::digest(format!("{id}{token}{}", chrono::Utc::now()).as_bytes())
    );
    let mut ask = crate::routes::hls::PlaybackAsk::parse(&body, &q);
    ask.request.max_height = max_streaming_height(&s, &auth, v.user).await?;
    // Jellyfin Web names the browser as its device; Firefox's MSE
    // ignores mp4 edit lists.
    ask.request.ignores_edit_lists = auth
        .client
        .device
        .as_deref()
        .is_some_and(|d| d.to_ascii_lowercase().contains("firefox"));
    crate::policy::limit_video_playback(&auth, &mut ask.request);
    let client = crate::downloads::client_of(&auth);
    if !is_audio && let Some(p) = &ask.profile {
        // What this phone plays, for its downloads later.
        s.downloads.remember(&client, p);
    }
    // The iPhone app asking how to download: what it would get.
    let iphone = match &ask.profile {
        Some(p)
            if !is_audio
                && s.downloads.enabled()
                && crate::downloads::is_iphone_download(&client, p) =>
        {
            crate::downloads::device_from(p, true)
        }
        _ => None,
    };
    for src in &mut sources {
        let sid = src["Id"].as_str().unwrap_or_default().to_owned();
        let container = src["Container"].as_str().unwrap_or("mkv").to_owned();
        let base = if is_audio { "Audio" } else { "Videos" };
        src["DirectStreamUrl"] = format!(
            "/{base}/{sid}/stream.{container}?Static=true&mediaSourceId={sid}&api_key={token}"
        )
        .into();
        if is_audio {
            let info = crate::item_dto::media_info(&item).unwrap_or_default();
            if let Some(url) = audio_transcode_url(&auth, &info, &ask, &sid, &token, &play_session)
            {
                src["SupportsDirectPlay"] = false.into();
                src["SupportsDirectStream"] = false.into();
                src["SupportsTranscoding"] = true.into();
                src["TranscodingUrl"] = url.into();
                src["TranscodingSubProtocol"] = "http".into();
                src["TranscodingContainer"] = audio_transcoding_profile(&ask)
                    .map_or("mp3", |t| t.container.as_str())
                    .to_owned()
                    .into();
            }
            continue;
        }
        // Direct play, remux or transcode, from the client's profile.
        let info = match sid.parse::<JfId>() {
            Ok(source_id) => {
                let mut item = s.db.item(source_id).await?;
                // Another version, not probed yet either.
                if item
                    .as_ref()
                    .and_then(crate::item_dto::media_info)
                    .is_none_or(|m| m.streams.is_empty())
                    && probe_now(&s, source_id).await
                {
                    item = s.db.item(source_id).await?;
                }
                match item {
                    Some(i) => match crate::item_dto::media_info(&i) {
                        Some(mut m) => {
                            // Sidecar subtitles too: a default one the
                            // client can't render is burned in.
                            m.streams
                                .extend(crate::item_dto::external_streams(&i).await);
                            Some((source_id, m, i.path))
                        }
                        None => None,
                    },
                    None => None,
                }
            }
            Err(_) => None,
        };
        // Tracks: the client's picks, else the user's defaults.
        let mut ask = ask.clone();
        let default_of = |k: &str| src[k].as_i64().and_then(|i| i32::try_from(i).ok());
        if ask.request.audio_stream_index.is_none() {
            ask.request.audio_stream_index = default_of("DefaultAudioStreamIndex");
        }
        if ask.request.subtitle_stream_index.is_none() {
            ask.request.subtitle_stream_index = default_of("DefaultSubtitleStreamIndex");
        }
        // What will play is what the client should show as selected.
        if let Some(a) = ask.request.audio_stream_index {
            src["DefaultAudioStreamIndex"] = a.into();
        }
        if let Some(i) = ask.request.subtitle_stream_index {
            src["DefaultSubtitleStreamIndex"] = i.into();
        }
        // Fonts for ASS/SSA subtitles.
        if let Some((source_id, m, Some(path))) = &info
            && m.streams.iter().any(|st| {
                st.kind == "Subtitle"
                    && !st.is_external
                    && st.codec.as_deref().is_some_and(|c| {
                        c.eq_ignore_ascii_case("ass") || c.eq_ignore_ascii_case("ssa")
                    })
            })
        {
            src["MediaAttachments"] = crate::routes::subtitles::media_attachments(
                &s,
                id,
                *source_id,
                std::path::Path::new(path),
                &token,
            )
            .await
            .into();
        }
        let mut plan = None;
        if let Some((source_id, m, path)) = &info
            && m.streams.iter().any(|st| st.kind == "Video")
        {
            let remuxable = match path {
                Some(p) => crate::routes::hls::keyframes(&s, std::path::Path::new(p), m)
                    .await
                    .is_some(),
                None => false,
            };
            plan = Some(crate::routes::hls::plan_source(
                &s,
                &ask,
                m,
                *source_id,
                &token,
                &play_session,
                auth.client.device_id.as_deref(),
                remuxable,
            ));
        }
        // An iPhone download: the small copy, as one file. It downloads
        // the `TranscodingUrl` as it is (an HLS playlist would be saved as
        // the film), so this is the only transcode it can be given.
        if let Some(dev) = iphone
            && let Some((_, m, Some(path))) = &info
        {
            let force = plan.as_ref().is_some_and(|p| p.transcoding_url.is_some());
            // The tracks it picked: its audio, and its subtitle burned in
            // (the app plays the file with no subtitles of its own).
            let audio = ask.request.audio_stream_index;
            let subtitle = ask.request.subtitle_stream_index.filter(|i| *i >= 0);
            let picks = jf_transcode::copies::Picks::new(m, audio, subtitle);
            if s.downloads
                .copy_for(std::path::Path::new(path), m, dev, force, &picks)
                .await
                .is_some()
            {
                src["SupportsDirectPlay"] = false.into();
                src["SupportsDirectStream"] = false.into();
                src["SupportsTranscoding"] = true.into();
                src["TranscodingUrl"] = format!(
                    "/Videos/{sid}/copy.mp4?MediaSourceId={sid}&Av1={}&Hevc={}&Force={force}{}{}&api_key={token}",
                    dev.av1,
                    dev.hevc,
                    picks
                        .audio
                        .map(|a| format!("&AudioStreamIndex={a}"))
                        .unwrap_or_default(),
                    picks
                        .burn_in
                        .as_ref()
                        .map(|(i, _)| format!("&SubtitleStreamIndex={i}"))
                        .unwrap_or_default(),
                )
                .into();
                src["TranscodingSubProtocol"] = "http".into();
                src["TranscodingContainer"] = "mp4".into();
                src["TranscodeReasons"] = json!(["ContainerBitrateExceedsLimit"]);
                crate::routes::subtitles::set_delivery(
                    src,
                    id,
                    &token,
                    &profiles,
                    jf_subtitles::delivery::PlayMethod::Transcode,
                    Some("mp4"),
                    false,
                );
                continue;
            }
            if force {
                // No copy to give: the app falls back to the plain file.
                src["SupportsTranscoding"] = false.into();
                if let Some(o) = src.as_object_mut() {
                    o.remove("TranscodingUrl");
                }
                plan = None;
            }
        }
        let (method, out_container, hls) = match &plan {
            Some(p) if p.transcoding_url.is_some() => {
                src["SupportsDirectPlay"] = false.into();
                // Clients read "direct stream" as "fetch the file as it is
                // (Static=true)" and skip the TranscodingUrl, so a remux
                // or partial transcode must not say so.
                src["SupportsDirectStream"] = false.into();
                src["SupportsTranscoding"] = true.into();
                src["TranscodingUrl"] = p.transcoding_url.clone().into();
                src["TranscodingSubProtocol"] = "hls".into();
                src["TranscodingContainer"] = p.container.into();
                src["TranscodeReasons"] = p.reasons.clone().into();
                (
                    jf_subtitles::delivery::PlayMethod::Transcode,
                    p.container.to_owned(),
                    true,
                )
            }
            _ => (
                jf_subtitles::delivery::PlayMethod::DirectPlay,
                container.clone(),
                false,
            ),
        };
        crate::routes::subtitles::set_delivery(
            src,
            id,
            &token,
            &profiles,
            method,
            Some(&out_container),
            hls,
        );
    }
    crate::policy::mark_sources(&auth, is_audio, &mut sources);
    Ok(Json(json!({
        "MediaSources": sources,
        "PlaySessionId": play_session,
    })))
}

/// Probe an item that has no media info yet, waiting at most 30 seconds.
/// Whether something was stored.
async fn probe_now(s: &AppState, id: JfId) -> bool {
    matches!(
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            s.refresher.probe_now(id)
        )
        .await,
        Ok(Ok(true))
    )
}

/// The file behind a media source: the item, or one of its versions.
async fn source_path(
    s: &AppState,
    v: &crate::routes::items::Viewer,
    id: JfId,
    q: &Q,
) -> ApiResult<PathBuf> {
    let (_, path) = source(s, v, id, q).await?;
    Ok(path)
}

/// The item (or the version `MediaSourceId` names) and its file.
async fn source(
    s: &AppState,
    v: &crate::routes::items::Viewer,
    id: JfId,
    q: &Q,
) -> ApiResult<(jf_db::Item, PathBuf)> {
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
    let path = item.path.clone().ok_or(ApiError::NotFound)?;
    if item.video_type.as_deref().is_some_and(|t| t != "VideoFile") {
        // Disc folders can't be served as one file; they need a remux.
        return Err(ApiError::BadRequest(
            "disc folders need transcoding, which is not available yet".into(),
        ));
    }
    Ok((item, PathBuf::from(path)))
}

/// A phone app downloading a film or episode gets a small copy (see
/// `crate::downloads`): the copy when it's ready, else 503 with a
/// `Retry-After` while it's made. `None`: serve the original.
async fn phone_copy(
    s: &AppState,
    auth: &Authed,
    v: &crate::routes::items::Viewer,
    id: JfId,
    q: &Q,
    req: Request,
    via_download_manager: bool,
) -> ApiResult<Result<Response, Request>> {
    let client = crate::downloads::client_of(auth);
    let Some(dev) = s.downloads.phone(&client, via_download_manager) else {
        return Ok(Err(req));
    };
    let (item, path) = source(s, v, id, q).await?;
    if item.kind.media_type() != Some("Video") {
        return Ok(Err(req));
    }
    let Some(info) = crate::item_dto::media_info(&item) else {
        return Ok(Err(req));
    };
    match s.downloads.request(&path, &info, dev, true).await {
        crate::downloads::Answer::Original => Ok(Err(req)),
        crate::downloads::Answer::Pending { retry_after } => {
            let mut resp = Response::new(Body::from(format!(
                "A smaller copy for your phone is being made; ready in about {} min.",
                retry_after.div_ceil(60)
            )));
            *resp.status_mut() = axum::http::StatusCode::SERVICE_UNAVAILABLE;
            let h = resp.headers_mut();
            h.insert(header::RETRY_AFTER, HeaderValue::from(retry_after));
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            Ok(Ok(resp))
        }
        crate::downloads::Answer::Ready(copy) => {
            let mut resp = serve_file(copy.clone(), req, true).await?;
            // Named like the original, with the copy's extension.
            let stem = path
                .file_stem()
                .and_then(|n| n.to_str())
                .unwrap_or("download")
                .replace('"', "");
            let ext = copy.extension().and_then(|e| e.to_str()).unwrap_or("mkv");
            if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{stem}.{ext}\""))
            {
                resp.headers_mut().insert(header::CONTENT_DISPOSITION, v);
            }
            Ok(Ok(resp))
        }
    }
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
        Some("wav") => "audio/wav",
        Some("aif" | "aiff") => "audio/aiff",
        Some("wma") => "audio/x-ms-wma",
        Some("ape") => "audio/x-ape",
        Some("wv") => "audio/x-wavpack",
        Some("dsf" | "dff") => "audio/dsd",
        Some("mka") => "audio/x-matroska",
        _ => "application/octet-stream",
    }
}

/// Serve a file with range, HEAD and conditional-request support.
pub(crate) async fn serve_file(
    path: PathBuf,
    req: Request,
    attachment: bool,
) -> ApiResult<Response> {
    if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
        return Err(ApiError::NotFound);
    }
    let mime = content_type(&path);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download")
        .replace('"', "");
    let resp = match ServeFile::new(&path).oneshot(req).await {
        Ok(r) => r,
        Err(never) => match never {},
    };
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
    if file == "copy.mp4" {
        return iphone_copy(&s, &auth, id, &q, req).await;
    }
    if !(file == "stream" || file.starts_with("stream.")) {
        return Err(ApiError::NotFound);
    }
    crate::policy::require_playback(&auth)?;
    let v = viewer(&auth, None)?;
    // Android's download manager fetching the file (Findroid's
    // downloads): a phone copy. Players streaming it get the original.
    let req = if q.bool("Static") == Some(true)
        && req
            .headers()
            .get(header::USER_AGENT)
            .and_then(|u| u.to_str().ok())
            .is_some_and(|u| u.starts_with("AndroidDownloadManager"))
    {
        match phone_copy(&s, &auth, &v, id, &q, req, true).await? {
            Ok(resp) => return Ok(resp),
            Err(req) => req,
        }
    } else {
        req
    };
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
    crate::policy::require_download(&auth)?;
    let v = viewer(&auth, None)?;
    let req = match phone_copy(&s, &auth, &v, id, &q, req, false).await? {
        Ok(resp) => return Ok(resp),
        Err(req) => req,
    };
    let path = source_path(&s, &v, id, &q).await?;
    serve_file(path, req, true).await
}

/// The iPhone app downloading the `TranscodingUrl` that `PlaybackInfo`
/// gave it: the small copy, sent as it is made when it isn't ready (see
/// `crate::downloads`), or the original if no copy can be made.
async fn iphone_copy(
    s: &AppState,
    auth: &Authed,
    id: JfId,
    q: &Q,
    req: Request,
) -> ApiResult<Response> {
    crate::policy::require_download(auth)?;
    let v = viewer(auth, None)?;
    let (item, path) = source(s, &v, id, q).await?;
    let dev = jf_transcode::copies::Device {
        av1: q.bool("Av1") == Some(true),
        hevc: q.bool("Hevc") != Some(false),
        apple: true,
    };
    let live = match crate::item_dto::media_info(&item) {
        Some(mut info) if item.kind.media_type() == Some("Video") => {
            // Sidecar subtitle files can be burned in too.
            info.streams
                .extend(crate::item_dto::external_streams(&item).await);
            let int = |k: &str| q.str(k).and_then(|v| v.parse::<i32>().ok());
            let picks = jf_transcode::copies::Picks::new(
                &info,
                int("AudioStreamIndex"),
                int("SubtitleStreamIndex"),
            );
            s.downloads
                .live(&path, &info, dev, q.bool("Force") == Some(true), &picks)
                .await
        }
        _ => None,
    };
    let stem = path
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or("download")
        .replace('"', "");
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{stem}.mp4\""));
    match live {
        None => serve_file(path, req, true).await,
        Some(crate::downloads::Live::Ready(copy)) => {
            let mut resp = serve_file(copy, req, true).await?;
            if let Ok(d) = disposition {
                resp.headers_mut().insert(header::CONTENT_DISPOSITION, d);
            }
            Ok(resp)
        }
        Some(crate::downloads::Live::Making(out)) => {
            use futures_util::StreamExt;
            let rx = s.downloads.stream(out);
            // Fused: the compression layer can poll again after the end.
            let body = Body::from_stream(
                futures_util::stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|chunk| (chunk, rx))
                })
                .fuse(),
            );
            let mut resp = Response::new(body);
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
            // Byte ranges once the copy is finished.
            h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            h.insert(
                header::CONTENT_ENCODING,
                HeaderValue::from_static("identity"),
            );
            if let Ok(d) = disposition {
                h.insert(header::CONTENT_DISPOSITION, d);
            }
            Ok(resp)
        }
    }
}

/// The playback user's "Max resolution" (Dashboard, Streaming
/// resolution): the user named by `UserId` (API keys have no user of
/// their own), else the caller.
async fn max_streaming_height(
    s: &AppState,
    auth: &Authed,
    user: Option<JfId>,
) -> ApiResult<Option<i32>> {
    let config = match (user, &auth.user) {
        (Some(id), Some((u, _))) if u.id == id => Some(u.configuration.clone()),
        (Some(id), _) => s.db.user_by_id(id).await?.map(|u| u.configuration),
        (None, u) => u.as_ref().map(|(u, _)| u.configuration.clone()),
    };
    Ok(config
        .as_ref()
        .and_then(|c| c.get("MaxStreamingHeight"))
        .and_then(Value::as_i64)
        .and_then(|h| i32::try_from(h).ok())
        .filter(|h| *h > 0))
}

/// The client's first audio transcoding profile.
fn audio_transcoding_profile(
    ask: &crate::routes::hls::PlaybackAsk,
) -> Option<&jf_transcode::profile::TranscodingProfile> {
    ask.profile.as_ref()?.transcoding_profiles.iter().find(|t| {
        t.kind.eq_ignore_ascii_case("audio")
            && !t.container.is_empty()
            && !t.protocol.eq_ignore_ascii_case("hls")
    })
}

/// For music: when the client's profile can't take the track as it is
/// (format, `MaxStreamingBitrate`, or direct play switched off), the
/// `/Audio/{id}/universal` URL that transcodes it to the client's
/// transcoding profile, as upstream's `TranscodingUrl`. `None` plays the
/// file directly.
fn audio_transcode_url(
    auth: &Authed,
    info: &jf_core::media::MediaInfo,
    ask: &crate::routes::hls::PlaybackAsk,
    sid: &str,
    token: &str,
    play_session: &str,
) -> Option<String> {
    let profile = ask.profile.as_ref()?;
    let target = audio_transcoding_profile(ask)?;
    if !ask.request.enable_transcoding || !crate::policy::may_transcode_audio(auth) {
        return None;
    }
    // One `container|codec` per pair, as `universal` takes them.
    let mut containers = Vec::new();
    for d in profile
        .direct_play_profiles
        .iter()
        .filter(|d| d.kind.is_empty() || d.kind.eq_ignore_ascii_case("audio"))
    {
        let codecs: Vec<&str> = d
            .audio_codec
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .collect();
        for c in d
            .container
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            if codecs.is_empty() {
                containers.push(c.to_owned());
            } else {
                containers.extend(codecs.iter().map(|k| format!("{c}|{k}")));
            }
        }
    }
    // The streaming limit decides direct play; the music transcoding
    // bitrate only sets the encode's.
    let max_bitrate = ask
        .request
        .max_streaming_bitrate
        .or(profile.max_streaming_bitrate);
    let encode_bitrate = profile
        .music_streaming_transcoding_bitrate
        .filter(|b| *b > 0);
    let codec = if target.audio_codec.is_empty() {
        target.container.clone()
    } else {
        target
            .audio_codec
            .split(',')
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let universal = jf_transcode::audio::UniversalAsk {
        containers: containers.clone(),
        audio_codec: Some(codec.clone()),
        transcoding_container: Some(target.container.clone()),
        max_streaming_bitrate: max_bitrate,
        audio_bitrate: encode_bitrate,
        max_channels: ask.request.max_audio_channels,
        ..Default::default()
    };
    let direct_ok = ask.request.enable_direct_play || ask.request.enable_direct_stream;
    if direct_ok && universal.direct_play_blocker(info).is_none() {
        return None;
    }
    let mut url = format!(
        "/Audio/{sid}/universal?MediaSourceId={sid}&PlaySessionId={play_session}&api_key={token}\
         &TranscodingContainer={}&AudioCodec={}&TranscodingProtocol=http",
        target.container, codec
    );
    if !containers.is_empty() && direct_ok {
        url.push_str("&Container=");
        url.push_str(&containers.join(","));
    }
    if let Some(device) = auth.client.device_id.as_deref() {
        url.push_str("&DeviceId=");
        url.push_str(&device.replace(['&', '#', ' '], "_"));
    }
    if let Some(b) = max_bitrate {
        url.push_str(&format!("&MaxStreamingBitrate={b}"));
    }
    if let Some(b) = encode_bitrate {
        url.push_str(&format!("&AudioBitRate={b}"));
    }
    if let Some(c) = ask.request.max_audio_channels {
        url.push_str(&format!("&MaxAudioChannels={c}"));
    }
    if let Some(t) = ask.start_ticks.filter(|t| *t > 0) {
        url.push_str(&format!("&StartTimeTicks={t}"));
    }
    Some(url)
}
