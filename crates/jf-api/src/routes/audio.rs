//! `/Audio/{id}/universal`: how Jellify and Jellyfin Web play music. The
//! track is sent as it is when the client lists its format, and otherwise
//! transcoded (see `jf_transcode::audio`).

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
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
    Router::new().route("/audio/{id}/universal", get(universal))
}

fn ask(q: &Q) -> UniversalAsk {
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
        // An HLS request gets a plain stream in the codec it asked for:
        // these URLs are played as files, by `<audio>` or AVPlayer.
        transcoding_container: q
            .str("TranscodingContainer")
            .filter(|_| {
                !q.str("TranscodingProtocol")
                    .is_some_and(|p| p.eq_ignore_ascii_case("hls"))
            })
            .map(str::to_owned),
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
    let v = viewer(&auth, None)?;
    let item = visible_item(&s, &v, id).await?;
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
