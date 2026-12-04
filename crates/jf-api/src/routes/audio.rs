//! `/Audio/{id}/universal`: how Jellify and Jellyfin Web play music. The
//! track is sent as it is when the client lists its format, and otherwise
//! transcoded (see `jf_transcode::audio`).

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderValue, header};
use axum::response::Response;
use axum::routing::get;
use jf_core::id::JfId;
use jf_transcode::audio::{AudioStream, UniversalAsk};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::media_info;
use crate::query::Q;
use crate::routes::items::{viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/audio/{id}/universal", get(universal))
        .route("/audio/{id}/master.m3u8", get(hls_master))
        .route("/audio/{id}/main.m3u8", get(hls_main))
        .route("/audio/{id}/hls1/{playlist}/{file}", get(hls_file))
}

/// The track, or the version of it named by `MediaSourceId`.
async fn track(s: &AppState, auth: &Authed, id: JfId, q: &Q) -> ApiResult<jf_db::Item> {
    let v = viewer(auth, None)?;
    let requested = visible_item(s, &v, id).await?;
    match q.id("MediaSourceId")? {
        Some(src) if src != id => {
            let other = visible_item(s, &v, src).await?;
            let group = |i: &jf_db::Item| i.primary_version_id.unwrap_or(i.id);
            if group(&other) == group(&requested) {
                Ok(other)
            } else {
                Err(ApiError::NotFound)
            }
        }
        _ => Ok(requested),
    }
}

/// Does the client want music over HLS?
fn wants_hls(q: &Q) -> bool {
    q.str("TranscodingProtocol")
        .is_some_and(|p| p.eq_ignore_ascii_case("hls"))
}

fn ask(q: &Q) -> UniversalAsk {
    let mut a = hls_ask(q);
    // An HTTP request in a container of its own; for HLS see `hls_ask`.
    if wants_hls(q) {
        a.transcoding_container = None;
    }
    a
}

fn hls_ask(q: &Q) -> UniversalAsk {
    UniversalAsk {
        // Not `Q::list`: `|` here separates a container from its codecs.
        containers: q
            .str("Container")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        audio_codec: q.str("AudioCodec").map(str::to_owned),
        transcoding_container: q.str("TranscodingContainer").map(str::to_owned),
        max_streaming_bitrate: q.int("MaxStreamingBitrate"),
        audio_bitrate: q.int("AudioBitRate"),
        max_channels: q.int("MaxAudioChannels"),
        transcoding_channels: q.int("TranscodingAudioChannels"),
        max_sample_rate: q.int("MaxAudioSampleRate"),
        max_bit_depth: q.int("MaxAudioBitDepth"),
    }
}

async fn universal(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    q: Q,
    req: Request,
) -> ApiResult<Response> {
    crate::policy::require_playback(&auth)?;
    let item = track(&s, &auth, id, &q).await?;
    if item.kind.media_type() != Some("Audio") {
        return Err(ApiError::NotFound);
    }
    let path = std::path::PathBuf::from(item.path.clone().ok_or(ApiError::NotFound)?);
    let info = media_info(&item).unwrap_or_default();
    let ask = ask(&q);
    // Without transcoding rights the file goes as it is, as upstream.
    let blocker = ask
        .direct_play_blocker(&info)
        .filter(|_| crate::policy::may_transcode_audio(&auth));
    let Some(why) = blocker else {
        return crate::routes::playback::serve_file(path, req, false).await;
    };
    // As upstream: a transcode over HLS answers with the master playlist,
    // whose relative URLs lead to `/Audio/{id}/main.m3u8`.
    if wants_hls(&q) {
        tracing::debug!(item = %id, reason = why, "music over HLS");
        let raw = req.uri().query().unwrap_or_default().to_owned();
        return Ok(master_playlist(&hls_ask(&q), &info, &raw));
    }
    let out = ask.output(&info);
    let start = q.int::<i64>("StartTimeTicks").unwrap_or(0).max(0) as f64 / 10_000_000.0;
    tracing::debug!(item = %id, reason = why, format = ?out.format, "transcoding music");
    let mime = HeaderValue::from_static(out.format.mime());
    match s
        .transcoder
        .audio(&path, &out, start)
        .await
        .map_err(|e| ApiError::Internal(format!("starting ffmpeg: {e}")))?
    {
        AudioStream::Cached(file) => {
            let resp = match ServeFile::new(&file).oneshot(req).await {
                Ok(r) => r,
                Err(never) => match never {},
            };
            let mut resp = resp.map(Body::new);
            let h = resp.headers_mut();
            h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            if h.contains_key(header::CONTENT_LENGTH) || h.contains_key(header::CONTENT_RANGE) {
                h.insert(header::CONTENT_TYPE, mime);
            }
            Ok(resp)
        }
        AudioStream::Live(rx) => {
            use futures_util::StreamExt;
            // Fused: the compression layer can poll again after the end.
            let body = Body::from_stream(
                futures_util::stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|chunk| (chunk, rx))
                })
                .fuse(),
            );
            let mut resp = Response::new(body);
            let h = resp.headers_mut();
            h.insert(header::CONTENT_TYPE, mime);
            // Byte ranges come once the transcode is cached.
            h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("none"));
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            // Encoded audio doesn't compress.
            h.insert(
                header::CONTENT_ENCODING,
                HeaderValue::from_static("identity"),
            );
            Ok(resp)
        }
    }
}

// ---------------------------------------------------------------- HLS

fn master_playlist(ask: &UniversalAsk, info: &jf_core::media::MediaInfo, raw: &str) -> Response {
    let codec = ask.hls_codec();
    let bandwidth = ask.output(info).bitrate.unwrap_or(192_000);
    let variant = jf_transcode::segments::Variant {
        uri: format!("main.m3u8?{raw}"),
        bandwidth,
        average_bandwidth: Some(bandwidth),
        width: None,
        height: None,
        frame_rate: None,
        codecs: jf_transcode::segments::audio_codec_string(codec.name()).map(str::to_owned),
        video_range: None,
    };
    crate::routes::hls::playlist(jf_transcode::segments::master_playlist(&[variant], &[]))
}

/// The track for an HLS request, and the encode behind its segments.
async fn hls_track(
    s: &AppState,
    auth: &Authed,
    id: JfId,
    q: &Q,
) -> ApiResult<(jf_core::media::MediaInfo, jf_transcode::command::EncodeSpec)> {
    let item = track(s, auth, id, q).await?;
    if item.kind.media_type() != Some("Audio") {
        return Err(ApiError::NotFound);
    }
    let path = std::path::PathBuf::from(item.path.clone().ok_or(ApiError::NotFound)?);
    let info = media_info(&item).unwrap_or_default();
    let spec = hls_ask(q).hls_spec(path, &info, s.config.transcoding.segment_seconds);
    Ok((info, spec))
}

/// `GET /Audio/{id}/master.m3u8`.
async fn hls_master(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    RawQuery(raw): RawQuery,
    q: Q,
) -> ApiResult<Response> {
    let (info, _) = hls_track(&s, &auth, id, &q).await?;
    Ok(master_playlist(
        &hls_ask(&q),
        &info,
        &raw.unwrap_or_default(),
    ))
}

/// `GET /Audio/{id}/main.m3u8`: the segments, named as upstream names them
/// (`hls1/main/-1.mp4` is the fMP4 init segment).
async fn hls_main(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    RawQuery(raw): RawQuery,
    q: Q,
) -> ApiResult<Response> {
    let (_, spec) = hls_track(&s, &auth, id, &q).await?;
    let raw = raw.unwrap_or_default();
    let ext = spec.container.extension();
    Ok(crate::routes::hls::playlist(
        jf_transcode::segments::media_playlist(
            &spec.layout,
            spec.container,
            Some(&format!("hls1/main/-1.mp4?{raw}")),
            |n| format!("hls1/main/{n}.{ext}?{raw}"),
        ),
    ))
}

/// `GET /Audio/{id}/hls1/{playlist}/{n}.{ext}`.
async fn hls_file(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, _playlist, file)): Path<(JfId, String, String)>,
    q: Q,
) -> ApiResult<Response> {
    let (_, spec) = hls_track(&s, &auth, id, &q).await?;
    let ext = spec.container.extension();
    let layout = spec.layout.clone();
    let stream = tokio::task::spawn_blocking(move || jf_transcode::Stream::new(spec))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    // Skipping to the next track stops the last one's encode.
    let who = crate::routes::hls::claim(&s, &q, &auth);
    let n: i64 = file
        .rsplit_once('.')
        .and_then(|(n, _)| n.parse().ok())
        .ok_or(ApiError::NotFound)?;
    let path = if n < 0 {
        let start = q
            .int::<i64>("StartTimeTicks")
            .map_or(0, |t| layout.index_at(t as f64 / 10_000_000.0));
        s.transcoder.init_segment(&stream, &who, start).await
    } else {
        s.transcoder
            .segment(
                &stream,
                &who,
                u32::try_from(n).map_err(|_| ApiError::NotFound)?,
            )
            .await
    }
    .map_err(|e| match e {
        jf_transcode::TranscodeError::OutOfRange(_) => ApiError::NotFound,
        other => ApiError::Internal(other.to_string()),
    })?;
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::NotFound)?;
    let mime = if ext == "ts" {
        "video/mp2t"
    } else {
        "audio/mp4"
    };
    let mut resp = Response::new(Body::from(bytes));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    Ok(resp)
}
