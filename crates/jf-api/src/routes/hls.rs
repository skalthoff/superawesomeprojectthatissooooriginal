//! HLS transcoding: the master playlist with one entry per quality level,
//! each level's playlist, and the segments behind them.
//!
//! Every URL carries the stream settings in its query string (see
//! `jf_transcode::plan`), so any request can be served on its own: after
//! a restart, by a second viewer, or for a segment far from the last one.
//! The segments themselves come from `jf_transcode::Transcoder`, which
//! starts an encode at the requested segment when a player seeks.

use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use jf_core::id::JfId;
use jf_core::media::MediaInfo;
use jf_transcode::plan::{self, StreamParams};
use jf_transcode::segments::{self, Layout, SubtitleRendition};
use jf_transcode::{Stream, TranscodeError};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::{external_streams, media_info};
use crate::query::Q;
use crate::routes::items::{viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/videos/{id}/master.m3u8", get(master))
        .route("/videos/{id}/main.m3u8", get(single_level))
        .route("/videos/{id}/hls1/{level}/{file}", get(level_file))
        .route("/videos/activeencodings", delete(stop_encodings))
}

/// What every HLS request needs: the file, its streams and the target.
struct Source {
    id: JfId,
    path: PathBuf,
    info: MediaInfo,
    item: jf_db::Item,
    target: jf_transcode::decision::Target,
    /// The segment grid: keyframes for a remux, fixed for an encode.
    layout: Layout,
}

/// Can `info`'s video be remuxed? Copied video is cut at the source's
/// keyframes, so it needs the file's keyframe index (Matroska Cues) or
/// keyframes the Keyframe Extractor task stored; without either the
/// video is encoded.
pub async fn keyframes(
    s: &AppState,
    path: &std::path::Path,
    info: &MediaInfo,
) -> Option<std::sync::Arc<[f64]>> {
    let video = jf_transcode::decision::main_video(info)?;
    if let Some(k) = s
        .transcoder
        .keyframes(path, info.container.as_deref(), video.index)
        .await
    {
        return Some(k);
    }
    // Found earlier by the Keyframe Extractor task, for this very file.
    let (size, mtime) = crate::library_jobs::file_stamp(path).await?;
    let p = path.to_str()?;
    let stored = s.db.stored_keyframes(p, size, mtime).await.ok()??;
    // Only a grid that fits the file (stored relative to its start).
    #[allow(clippy::cast_precision_loss)]
    let duration = info.run_time_ticks.map(|t| t as f64 / 10_000_000.0);
    crate::library_jobs::keyframe_grid(&stored, 0.0, duration).map(Into::into)
}

async fn source(s: &AppState, auth: &Authed, id: JfId, q: &Q) -> ApiResult<Source> {
    let v = viewer(auth, None)?;
    let requested = visible_item(s, &v, id).await?;
    let item = match q.id("MediaSourceId")? {
        Some(src) if src != id => {
            let other = visible_item(s, &v, src).await?;
            let group = |i: &jf_db::Item| i.primary_version_id.unwrap_or(i.id);
            if group(&other) != group(&requested) {
                return Err(ApiError::NotFound);
            }
            other
        }
        _ => requested,
    };
    let path = item
        .path
        .clone()
        .map(PathBuf::from)
        .ok_or(ApiError::NotFound)?;
    let info = media_info(&item)
        .ok_or_else(|| ApiError::BadRequest("file has not been probed yet".into()))?;
    if info.streams.iter().all(|st| st.kind != "Video") {
        return Err(ApiError::BadRequest("no video stream".into()));
    }
    let params = StreamParams::from_query(|n| q.str(n).map(str::to_owned));
    let kf = keyframes(s, &path, &info).await;
    let target = params.target(&info, s.transcoder.hardware().encoders, kf.is_some());
    crate::policy::check_hls(auth, &target)?;
    let layout = plan::layout_for(
        &target,
        &info,
        kf.as_deref(),
        s.config.transcoding.segment_seconds,
    );
    Ok(Source {
        id: item.id,
        path,
        info,
        item,
        target,
        layout,
    })
}

pub(crate) fn playlist(body: String) -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/vnd.apple.mpegurl"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ],
        body,
    )
        .into_response()
}

/// Who a request belongs to, for stopping its encodes on a seek.
/// Tell the transcoder which device the play session is on, so the
/// device's previous play session (the episode it skipped past) stops.
pub(crate) fn claim(s: &AppState, q: &Q, auth: &Authed) -> String {
    let who = owner(q, auth);
    if let Some(device) = q.str("DeviceId").or(auth.client.device_id.as_deref())
        && device != who
    {
        s.transcoder.claim(device, &who);
    }
    who
}

pub(crate) fn owner(q: &Q, auth: &Authed) -> String {
    q.str("PlaySessionId")
        .or_else(|| q.str("DeviceId"))
        .map(str::to_owned)
        .or_else(|| auth.client.token.clone())
        .unwrap_or_else(|| "anonymous".into())
}

async fn master(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    RawQuery(raw): RawQuery,
    q: Q,
) -> ApiResult<Response> {
    let src = source(&s, &auth, id, &q).await?;
    claim(&s, &q, &auth);
    let raw = raw.unwrap_or_default();
    let levels = plan::levels(&src.target, &src.info, s.config.transcoding.max_levels);
    let variants = plan::variants(&src.target, &src.info, &levels, |i| {
        format!("hls1/{i}/main.m3u8?{raw}")
    });
    // Text subtitles the client wants inside the stream.
    let mut subs = Vec::new();
    if q.str("SubtitleMethod")
        .is_some_and(|m| m.eq_ignore_ascii_case("Hls"))
        && let Some(idx) = q.int::<i32>("SubtitleStreamIndex")
    {
        let external = external_streams(&src.item).await;
        let stream = src
            .info
            .streams
            .iter()
            .chain(external.iter())
            .find(|st| st.kind == "Subtitle" && st.index == idx);
        if let Some(st) = stream {
            let token = auth.client.token.clone().unwrap_or_default();
            let seg = src.layout.segment;
            subs.push(SubtitleRendition {
                name: st
                    .display_title
                    .clone()
                    .unwrap_or_else(|| "Subtitles".into()),
                language: st.language.clone(),
                default: true,
                forced: st.is_forced,
                uri: format!(
                    "/Videos/{}/{}/Subtitles/{idx}/subtitles.m3u8?SegmentLength={}&api_key={token}",
                    src.id,
                    src.id,
                    seg.ceil() as i64
                ),
            });
        }
    }
    let mut body = segments::master_playlist(&variants, &subs);
    // Trickplay tile playlists, for players that show them from the
    // stream (Apple's), as upstream does unless EnableTrickplay=false.
    if q.bool("EnableTrickplay").unwrap_or(true) {
        let token = auth.client.token.clone().unwrap_or_default();
        let sets = s.db.trickplay_infos(&[src.id]).await?;
        for t in sets.get(&src.id).into_iter().flatten() {
            body.push_str(&format!(
                "#EXT-X-IMAGE-STREAM-INF:BANDWIDTH={},RESOLUTION={}x{},CODECS=\"jpeg\",URI=\"Trickplay/{}/tiles.m3u8?MediaSourceId={}&ApiKey={token}\"\n",
                t.bandwidth,
                t.width,
                t.height,
                t.width,
                src.id.to_n(),
            ));
        }
    }
    Ok(playlist(body))
}

/// The playlist of one level, with segment URLs relative to `prefix`.
fn level_playlist(src: &Source, prefix: &str, raw: &str) -> String {
    let ext = src.target.container.extension();
    segments::media_playlist(
        &src.layout,
        src.target.container,
        Some(&format!("{prefix}init.mp4?{raw}")),
        |n| format!("{prefix}{n}.{ext}?{raw}"),
    )
}

/// `main.m3u8` without a master playlist: the top level only. Some
/// clients ask for it directly.
async fn single_level(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    RawQuery(raw): RawQuery,
    q: Q,
) -> ApiResult<Response> {
    let src = source(&s, &auth, id, &q).await?;
    let raw = raw.unwrap_or_default();
    Ok(playlist(level_playlist(&src, "hls1/0/", &raw)))
}

async fn level_file(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, level, file)): Path<(JfId, String, String)>,
    RawQuery(raw): RawQuery,
    q: Q,
) -> ApiResult<Response> {
    let src = source(&s, &auth, id, &q).await?;
    let raw = raw.unwrap_or_default();
    let levels = plan::levels(&src.target, &src.info, s.config.transcoding.max_levels);
    let level_index: usize = level.parse().map_err(|_| ApiError::NotFound)?;
    let lvl = *levels.get(level_index).ok_or(ApiError::NotFound)?;
    if file.eq_ignore_ascii_case("main.m3u8") {
        return Ok(playlist(level_playlist(&src, "", &raw)));
    }
    let layout = src.layout.clone();
    let external = external_streams(&src.item).await;
    let fonts = if src.target.burn_subtitle_index.is_some() {
        jf_subtitles::fonts::fonts_dir(
            &s.config.ffmpeg,
            &s.config.ffprobe,
            &s.config.cache_dir,
            &src.path,
        )
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    let spec = plan::encode_spec(
        src.path.clone(),
        &src.info,
        &src.target,
        lvl,
        layout.clone(),
        &external,
        fonts,
    );
    let stream = tokio::task::spawn_blocking(move || Stream::new(spec))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let who = claim(&s, &q, &auth);
    let ext = src.target.container.extension();

    let path = if file.eq_ignore_ascii_case("init.mp4") {
        let start = q
            .int::<i64>("StartTimeTicks")
            .map_or(0, |t| layout.index_at(t as f64 / 10_000_000.0));
        s.transcoder.init_segment(&stream, &who, start).await
    } else {
        let n: u32 = file
            .strip_suffix(&format!(".{ext}"))
            .and_then(|n| n.parse().ok())
            .ok_or(ApiError::NotFound)?;
        s.transcoder.segment(&stream, &who, n).await
    }
    .map_err(|e| match e {
        TranscodeError::OutOfRange(_) => ApiError::NotFound,
        other => ApiError::Internal(other.to_string()),
    })?;

    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::NotFound)?;
    let mime = if ext == "ts" && !file.ends_with(".mp4") {
        "video/mp2t"
    } else {
        "video/mp4"
    };
    let mut resp = Response::new(Body::from(bytes));
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    // A segment never changes for its URL.
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    Ok(resp)
}

/// `DELETE /Videos/ActiveEncodings`: the player stopped.
async fn stop_encodings(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<StatusCode> {
    let _ = viewer(&auth, None)?;
    if let Some(ps) = q.str("PlaySessionId") {
        s.transcoder.stop_owner(ps);
    } else if let Some(d) = q.str("DeviceId") {
        s.transcoder.stop_owner(d);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The request part of `PlaybackInfo`: the client's `DeviceProfile` and
/// its switches, read from the JSON body (as the apps send them) or the
/// query string.
#[derive(Clone)]
pub struct PlaybackAsk {
    pub profile: Option<jf_transcode::DeviceProfile>,
    pub request: jf_transcode::PlaybackRequest,
    pub start_ticks: Option<i64>,
}

impl PlaybackAsk {
    #[must_use]
    pub fn parse(body: &[u8], q: &Q) -> Self {
        let json: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        let field = |name: &str| -> Option<serde_json::Value> {
            json.as_object()?
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
                .filter(|v| !v.is_null())
        };
        let int = |name: &str| -> Option<i64> {
            field(name)
                .and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                })
                .or_else(|| q.int(name))
        };
        let flag = |name: &str, d: bool| -> bool {
            field(name)
                .and_then(|v| {
                    v.as_bool()
                        .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("true")))
                })
                .or_else(|| q.bool(name))
                .unwrap_or(d)
        };
        let profile = field("DeviceProfile").and_then(|p| serde_json::from_value(p).ok());
        let i32_of = |n: &str| int(n).and_then(|v| i32::try_from(v).ok());
        Self {
            profile,
            request: jf_transcode::PlaybackRequest {
                max_streaming_bitrate: int("MaxStreamingBitrate"),
                audio_stream_index: i32_of("AudioStreamIndex"),
                subtitle_stream_index: i32_of("SubtitleStreamIndex"),
                max_audio_channels: i32_of("MaxAudioChannels"),
                enable_direct_play: flag("EnableDirectPlay", true),
                enable_direct_stream: flag("EnableDirectStream", true),
                enable_transcoding: flag("EnableTranscoding", true),
                allow_video_stream_copy: flag("AllowVideoStreamCopy", true),
                allow_audio_stream_copy: flag("AllowAudioStreamCopy", true),
                always_burn_in_when_transcoding: flag("AlwaysBurnInSubtitleWhenTranscoding", false),
                // The user's setting, filled in by the caller.
                max_height: None,
                ignores_edit_lists: false,
            },
            start_ticks: int("StartTimeTicks"),
        }
    }
}

/// What `PlaybackInfo` says about one media source.
pub struct SourcePlan {
    /// `None` when the source is played directly.
    pub transcoding_url: Option<String>,
    pub container: &'static str,
    pub reasons: Vec<&'static str>,
}

/// Decide how a client plays `info`, and build the transcoding URL.
/// `remuxable`: the file has a keyframe index, so its video can be copied.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn plan_source(
    s: &AppState,
    ask: &PlaybackAsk,
    info: &MediaInfo,
    source_id: JfId,
    token: &str,
    play_session: &str,
    device_id: Option<&str>,
    remuxable: bool,
) -> SourcePlan {
    use jf_transcode::decision::{PlayMethod, SubtitleDelivery};
    // No profile, or one that says nothing about containers and codecs
    // (some send only subtitle profiles): the client decides itself.
    let Some(profile) = ask
        .profile
        .as_ref()
        .filter(|p| !p.direct_play_profiles.is_empty() || !p.transcoding_profiles.is_empty())
    else {
        return SourcePlan {
            transcoding_url: None,
            container: "",
            reasons: Vec::new(),
        };
    };
    let encoders = s.transcoder.hardware().encoders;
    let d = jf_transcode::decide(info, profile, &ask.request, encoders);
    let reasons: Vec<&'static str> = d.reasons.iter().map(|r| r.as_str()).collect();
    let Some(target) = d.target.filter(|_| d.method != PlayMethod::DirectPlay) else {
        return SourcePlan {
            transcoding_url: None,
            container: "",
            reasons,
        };
    };
    let params = StreamParams::from_target(&target, info);
    // What the segment requests will actually do with these parameters.
    let effective = params.target(info, encoders, remuxable);
    let subtitle_hls = d.subtitle == Some(SubtitleDelivery::Hls);
    let mut url = format!(
        "/videos/{source_id}/master.m3u8?MediaSourceId={source_id}&PlaySessionId={play_session}&api_key={token}&{}",
        params.to_query()
    );
    if let Some(dev) = device_id {
        url.push_str("&DeviceId=");
        url.push_str(&dev.replace(['&', '#', ' '], "_"));
    }
    if subtitle_hls && let Some(i) = ask.request.subtitle_stream_index {
        url.push_str(&format!("&SubtitleStreamIndex={i}&SubtitleMethod=Hls"));
    }
    if let Some(t) = ask.start_ticks {
        url.push_str(&format!("&StartTimeTicks={t}"));
    }
    if !reasons.is_empty() {
        url.push_str("&TranscodeReasons=");
        url.push_str(&reasons.join(","));
    }
    SourcePlan {
        transcoding_url: Some(url),
        container: effective.container.extension(),
        reasons,
    }
}
