//! Subtitles: converted streams, HLS subtitle playlists, uploads and
//! deletes, and the delivery choice `PlaybackInfo` reports per track.

use std::path::{Path as FsPath, PathBuf};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_core::media::MediaStream;
use jf_db::Item;
use jf_subtitles::delivery::{self, Method, PlayMethod, SubtitleProfile};
use jf_subtitles::extract::{Loaded, Source};
use serde::Deserialize;
use serde_json::Value;

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::item_dto::{external_streams, media_info};
use crate::query::Q;
use crate::routes::items::{viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/videos/{id}/{source}/subtitles/{index}/{file}",
            get(subtitle),
        )
        .route(
            "/videos/{id}/{source}/subtitles/{index}/{start}/{file}",
            get(subtitle_at),
        )
        .route("/videos/{id}/subtitles", post(upload))
        .route("/videos/{id}/subtitles/{index}", delete(remove))
        .route(
            "/items/{id}/remotesearch/subtitles/{key}",
            get(remote_search).post(remote_download),
        )
        .route(
            "/providers/subtitles/subtitles/{subtitle_id}",
            get(remote_fetch),
        )
        .route("/videos/{id}/{source}/attachments/{index}", get(attachment))
        .route(
            "/fallbackfont/fonts",
            get(|| async { Json(Vec::<Value>::new()) }),
        )
}

/// The subtitle profiles a `PlaybackInfo` request body carries, or the web
/// client's when it sends none.
pub fn profiles_from_body(body: &[u8]) -> Vec<SubtitleProfile> {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| {
            let dp = v.get("DeviceProfile")?.get("SubtitleProfiles")?.clone();
            serde_json::from_value::<Vec<SubtitleProfile>>(dp).ok()
        })
        .filter(|p| !p.is_empty())
        .unwrap_or_else(delivery::web_defaults)
}

/// Set `DeliveryMethod` and `DeliveryUrl` on each subtitle stream of a
/// `MediaSourceInfo`, for a client with `profiles`.
pub fn set_delivery(
    source: &mut Value,
    item_id: JfId,
    token: &str,
    profiles: &[SubtitleProfile],
    play: PlayMethod,
    container: Option<&str>,
    hls: bool,
) {
    let sid = source["Id"].as_str().unwrap_or_default().to_owned();
    let Some(streams) = source["MediaStreams"].as_array_mut() else {
        return;
    };
    for st in streams.iter_mut().filter(|st| st["Type"] == "Subtitle") {
        let Ok(stream) = serde_json::from_value::<MediaStream>(st.clone()) else {
            continue;
        };
        let choice = delivery::choose(&stream, profiles, play, container, hls);
        st["DeliveryMethod"] = choice.method.as_str().into();
        if choice.method == Method::External {
            st["DeliveryUrl"] = format!(
                "/Videos/{item_id}/{sid}/Subtitles/{}/0/Stream.{}?api_key={token}",
                stream.index,
                choice.format.to_ascii_lowercase()
            )
            .into();
            st["IsExternalUrl"] = false.into();
        }
    }
}

async fn subtitle(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, source, index, file)): Path<(JfId, String, i32, String)>,
    q: Q,
) -> ApiResult<Response> {
    if file.eq_ignore_ascii_case("subtitles.m3u8") {
        return playlist(&s, &auth, id, &source, &q).await;
    }
    let start = q.str("StartPositionTicks").and_then(|v| v.parse().ok());
    subtitle_stream(&s, &auth, &source, id, index, &file, start.unwrap_or(0), &q).await
}

async fn subtitle_at(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, source, index, start, file)): Path<(JfId, String, i32, i64, String)>,
    q: Q,
) -> ApiResult<Response> {
    let start = q
        .str("StartPositionTicks")
        .and_then(|v| v.parse().ok())
        .unwrap_or(start);
    subtitle_stream(&s, &auth, &source, id, index, &file, start, &q).await
}

/// The video a media source id names (the item itself or a version).
async fn source_item(s: &AppState, auth: &Authed, id: JfId, source: &str) -> ApiResult<Item> {
    let v = viewer(auth, None)?;
    let source: JfId = source.parse().unwrap_or(id);
    let item = visible_item(s, &v, source).await?;
    if item.kind == ItemKind::CollectionFolder || item.kind.media_type().is_none() {
        return Err(ApiError::NotFound);
    }
    Ok(item)
}

/// Every subtitle stream of a video: embedded ones, then files beside it.
async fn subtitle_streams(item: &Item) -> (Vec<MediaStream>, Vec<MediaStream>) {
    let embedded = media_info(item)
        .map(|m| m.streams)
        .unwrap_or_default()
        .into_iter()
        .filter(|st| st.kind == "Subtitle")
        .collect();
    (embedded, external_streams(item).await)
}

#[allow(clippy::too_many_arguments, reason = "route parameters")]
async fn subtitle_stream(
    s: &AppState,
    auth: &Authed,
    source: &str,
    id: JfId,
    index: i32,
    file: &str,
    start: i64,
    q: &Q,
) -> ApiResult<Response> {
    let item = source_item(s, auth, id, source).await?;
    let format = file
        .rsplit_once('.')
        .map(|(_, f)| jf_subtitles::canonical_format(f))
        .ok_or(ApiError::NotFound)?;
    let end = q
        .str("EndPositionTicks")
        .and_then(|v| v.parse::<i64>().ok());
    let copy_ts = q.bool("CopyTimestamps").unwrap_or(false);
    let time_map = q.bool("AddVttTimeMap").unwrap_or(false);

    let (embedded, external) = subtitle_streams(&item).await;
    let media = item.path.clone().ok_or(ApiError::NotFound)?;
    let codes: Vec<(i32, String)> = embedded
        .iter()
        .map(|st| (st.index, st.codec.clone().unwrap_or_default()))
        .collect();
    let loaded = if embedded.iter().any(|st| st.index == index) {
        s.subtitles
            .load(Source::Embedded {
                media: FsPath::new(&media),
                streams: &codes,
                index,
            })
            .await
    } else if let Some(st) = external.iter().find(|st| st.index == index) {
        let path = PathBuf::from(st.path.clone().ok_or(ApiError::NotFound)?);
        s.subtitles
            .load(Source::External {
                path: &path,
                codec: st.codec.as_deref().unwrap_or_default(),
            })
            .await
    } else {
        return Err(ApiError::NotFound);
    };
    let loaded = loaded.map_err(|e| match e {
        jf_subtitles::SubtitleError::UnsupportedFormat(f) => ApiError::BadRequest(format!(
            "subtitle format {f} can't be converted; it needs burning in"
        )),
        other => ApiError::Internal(other.to_string()),
    })?;

    let body = match loaded {
        Loaded::Binary { path, format: have } => {
            if have != format {
                return Err(ApiError::BadRequest(format!(
                    "a {have} subtitle can't be converted to {format}"
                )));
            }
            tokio::fs::read(&path)
                .await
                .map_err(|e| ApiError::Internal(e.to_string()))?
        }
        Loaded::Text { text, format: have } => {
            let windowed = start > 0 || end.is_some_and(|e| e > 0);
            // ASS/SSA keep their styles, positions and signs only as they
            // are; renderers draw them against the video's own clock.
            let styled = have == "ass" || have == "ssa";
            let text = if have == format && (!windowed || styled) {
                // As upstream: the original when nothing changes.
                text
            } else {
                let mut track = jf_subtitles::parse::parse(&text, &have)
                    .map_err(|e| ApiError::Internal(e.to_string()))?;
                track.window(start, end, copy_ts);
                jf_subtitles::write::write(&track, &format)
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?
            };
            let text = if format == "vtt" && time_map {
                jf_subtitles::hls::add_time_map(&text)
            } else {
                text
            };
            text.into_bytes()
        }
    };
    let mut resp = Body::from(body).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(jf_subtitles::mime_type(&format)),
    );
    Ok(resp)
}

async fn playlist(
    s: &AppState,
    auth: &Authed,
    id: JfId,
    source: &str,
    q: &Q,
) -> ApiResult<Response> {
    let item = source_item(s, auth, id, source).await?;
    let runtime = item
        .run_time_ticks
        .or_else(|| media_info(&item).and_then(|m| m.run_time_ticks))
        .unwrap_or(0);
    let seg = q
        .str("SegmentLength")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let token = auth.client.token.clone().unwrap_or_default();
    let text = jf_subtitles::hls::playlist(runtime, seg, &token).ok_or_else(|| {
        ApiError::BadRequest("HLS subtitles need a runtime and a SegmentLength above 0".into())
    })?;
    let mut resp = Body::from(text).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-mpegURL"),
    );
    Ok(resp)
}

/// Upstream's `SubtitleManagement` policy: admins, or users allowed to
/// manage subtitles.
fn can_manage(auth: &Authed) -> bool {
    auth.is_admin()
        || auth.user.as_ref().is_some_and(|(u, _)| {
            u.policy
                .get("EnableSubtitleManagement")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UploadSubtitle {
    language: String,
    format: String,
    #[serde(default)]
    is_forced: bool,
    #[serde(default)]
    is_hearing_impaired: bool,
    /// Base64 of the file.
    data: String,
}

/// The file name for a subtitle saved beside `video`, as upstream's
/// `SubtitleManager` names them: `Video.eng.forced.sdh.srt`.
pub(crate) fn subtitle_file_name(
    video: &FsPath,
    language: &str,
    forced: bool,
    hearing_impaired: bool,
    format: &str,
) -> Option<PathBuf> {
    let stem = video.file_stem()?.to_str()?;
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect()
    };
    let mut name = stem.to_owned();
    let lang = clean(language).to_ascii_lowercase();
    if !lang.is_empty() {
        name.push('.');
        name.push_str(&lang);
    }
    if forced {
        name.push_str(".forced");
    }
    if hearing_impaired {
        name.push_str(".sdh");
    }
    let ext = clean(format).to_ascii_lowercase();
    if ext.is_empty() {
        return None;
    }
    name.push('.');
    name.push_str(&ext);
    Some(video.with_file_name(name))
}

/// Save a subtitle file beside the video, numbering it if one with the
/// same name exists.
pub(crate) async fn save_beside(target: PathBuf, bytes: &[u8]) -> std::io::Result<PathBuf> {
    let mut path = target.clone();
    let mut n = 1;
    while tokio::fs::try_exists(&path).await.unwrap_or(false) {
        // Video.eng.srt -> Video.eng.1.srt
        let ext = target
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        let base = target.with_extension("");
        path = PathBuf::from(format!("{}.{n}.{ext}", base.display()));
        n += 1;
    }
    tokio::fs::write(&path, bytes).await?;
    Ok(path)
}

async fn upload(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    Json(body): Json<UploadSubtitle>,
) -> ApiResult<StatusCode> {
    if !can_manage(&auth) {
        return Err(ApiError::Forbidden);
    }
    let v = viewer(&auth, None)?;
    let item = visible_item(&s, &v, id).await?;
    let video = item.path.clone().ok_or(ApiError::NotFound)?;
    if item.kind.media_type() != Some("Video") {
        return Err(ApiError::BadRequest(
            "subtitles can only be added to videos".into(),
        ));
    }
    let format = jf_subtitles::canonical_format(&body.format);
    if !matches!(
        format.as_str(),
        "srt" | "vtt" | "ass" | "ssa" | "sup" | "sub" | "smi"
    ) {
        return Err(ApiError::BadRequest(format!("unsupported format {format}")));
    }
    let bytes = decode_base64(body.data.trim())
        .ok_or_else(|| ApiError::BadRequest("Data is not valid base64".into()))?;
    let target = subtitle_file_name(
        FsPath::new(&video),
        &body.language,
        body.is_forced,
        body.is_hearing_impaired,
        &format,
    )
    .ok_or_else(|| ApiError::BadRequest("bad file name".into()))?;
    let saved = save_beside(target, &bytes)
        .await
        .map_err(|e| ApiError::Internal(format!("saving subtitle: {e}")))?;
    tracing::info!(item = %id, path = %saved.display(), "subtitle uploaded");
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, index)): Path<(JfId, i32)>,
) -> ApiResult<StatusCode> {
    if !can_manage(&auth) {
        return Err(ApiError::Forbidden);
    }
    let v = viewer(&auth, None)?;
    let item = visible_item(&s, &v, id).await?;
    let external = external_streams(&item).await;
    let st = external
        .iter()
        .find(|st| st.index == index)
        .ok_or_else(|| {
            ApiError::BadRequest("only external subtitle files can be deleted".into())
        })?;
    let path = st.path.clone().ok_or(ApiError::NotFound)?;
    tokio::fs::remove_file(&path)
        .await
        .map_err(|e| ApiError::Internal(format!("deleting {path}: {e}")))?;
    tracing::info!(item = %id, %path, "subtitle deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// Standard base64, padding optional, whitespace ignored.
fn decode_base64(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    }
    let clean: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    let trimmed = clean
        .strip_suffix(b"==")
        .or_else(|| clean.strip_suffix(b"="))
        .unwrap_or(&clean);
    let mut out = Vec::with_capacity(trimmed.len() * 3 / 4);
    for chunk in trimmed.chunks(4) {
        let mut acc = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            acc |= val(*c)? << (18 - 6 * i);
        }
        let bytes = acc.to_be_bytes();
        match chunk.len() {
            4 => out.extend_from_slice(&bytes[1..4]),
            3 => out.extend_from_slice(&bytes[1..3]),
            2 => out.push(bytes[1]),
            _ => return None,
        }
    }
    Some(out)
}

pub(crate) fn provider_id(item: &Item, key: &str) -> Option<String> {
    item.metadata
        .get("ProviderIds")?
        .as_object()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .and_then(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

fn os_error(e: jf_subtitles::opensubtitles::OsError) -> ApiError {
    use jf_subtitles::opensubtitles::OsError;
    match e {
        OsError::NotConfigured => ApiError::BadRequest(
            "OpenSubtitles is not set up: add [opensubtitles] api_key to the server config".into(),
        ),
        OsError::BadId(id) => ApiError::BadRequest(format!("bad subtitle id {id}")),
        OsError::Api { status, message } if (400..500).contains(&status) => {
            ApiError::BadRequest(format!("OpenSubtitles: {message} ({status})"))
        }
        other => ApiError::Internal(other.to_string()),
    }
}

/// Upstream's `SearchRemoteSubtitles`.
async fn remote_search(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, language)): Path<(JfId, String)>,
    q: Q,
) -> ApiResult<Json<Value>> {
    if !can_manage(&auth) {
        return Err(ApiError::Forbidden);
    }
    let v = viewer(&auth, None)?;
    let item = visible_item(&s, &v, id).await?;
    let is_episode = item.kind == ItemKind::Episode;
    let series = match item.series_id {
        Some(sid) if is_episode => s.db.item(sid).await?,
        _ => None,
    };
    let moviehash = match &item.path {
        Some(p) => jf_subtitles::opensubtitles::moviehash(FsPath::new(p))
            .await
            .ok(),
        None => None,
    };
    let query = jf_subtitles::opensubtitles::Query {
        language,
        is_episode,
        name: item.name.clone(),
        year: item.production_year,
        imdb_id: provider_id(&item, "Imdb"),
        tmdb_id: provider_id(&item, "Tmdb"),
        series_imdb_id: series.as_ref().and_then(|s| provider_id(s, "Imdb")),
        series_tmdb_id: series.as_ref().and_then(|s| provider_id(s, "Tmdb")),
        series_name: series.as_ref().map(|s| s.name.clone()),
        season: item.parent_index_number,
        episode: item.index_number,
        moviehash,
        perfect_match: q.bool("IsPerfectMatch").unwrap_or(false),
    };
    let found = s.opensubtitles.search(&query).await.map_err(os_error)?;
    Ok(Json(serde_json::to_value(found).unwrap_or_default()))
}

/// Upstream's `DownloadRemoteSubtitles`: fetch and save beside the video.
async fn remote_download(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, subtitle_id)): Path<(JfId, String)>,
) -> ApiResult<StatusCode> {
    if !can_manage(&auth) {
        return Err(ApiError::Forbidden);
    }
    let v = viewer(&auth, None)?;
    let item = visible_item(&s, &v, id).await?;
    let video = item.path.clone().ok_or(ApiError::NotFound)?;
    let d = s
        .opensubtitles
        .download(&subtitle_id)
        .await
        .map_err(os_error)?;
    let target = subtitle_file_name(
        FsPath::new(&video),
        &d.three_letter_language,
        d.forced,
        d.hearing_impaired,
        &jf_subtitles::canonical_format(&d.format),
    )
    .ok_or_else(|| ApiError::BadRequest("bad file name".into()))?;
    let saved = save_beside(target, &d.bytes)
        .await
        .map_err(|e| ApiError::Internal(format!("saving subtitle: {e}")))?;
    tracing::info!(item = %id, path = %saved.display(), "subtitle downloaded from OpenSubtitles");
    Ok(StatusCode::NO_CONTENT)
}

/// Upstream's `GetRemoteSubtitles`: the file itself, for a preview.
async fn remote_fetch(
    State(s): State<AppState>,
    auth: Authed,
    Path(subtitle_id): Path<String>,
) -> ApiResult<Response> {
    if !can_manage(&auth) {
        return Err(ApiError::Forbidden);
    }
    let d = s
        .opensubtitles
        .download(&subtitle_id)
        .await
        .map_err(os_error)?;
    let mut resp = Body::from(d.bytes).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(jf_subtitles::mime_type(&d.format)),
    );
    Ok(resp)
}

/// The fonts a file carries for its ASS/SSA subtitles, as `MediaAttachments`
/// (Jellyfin Web hands their URLs to its subtitle renderer). Read from the
/// file when asked, so already-scanned files need no rescan.
pub async fn media_attachments(
    s: &AppState,
    item: JfId,
    source: JfId,
    path: &FsPath,
    token: &str,
) -> Vec<Value> {
    let Ok(list) = jf_subtitles::fonts::attachments(&s.config.ffprobe, path).await else {
        return Vec::new();
    };
    list.into_iter()
        .filter(jf_subtitles::fonts::is_font)
        .map(|a| {
            serde_json::json!({
                "Codec": a.codec,
                "Index": a.index,
                "FileName": a.file_name,
                "MimeType": font_mime(&a),
                "DeliveryUrl": format!(
                    "/Videos/{item}/{source}/Attachments/{}?api_key={token}",
                    a.index
                ),
            })
        })
        .collect()
}

/// A font type Jellyfin Web accepts: files often say
/// `application/octet-stream`, which it would skip.
fn font_mime(a: &jf_subtitles::fonts::Attachment) -> &'static str {
    let name = a
        .file_name
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mime = a
        .mime_type
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.ends_with(".woff2") {
        "font/woff2"
    } else if name.ends_with(".woff") {
        "font/woff"
    } else if name.ends_with(".otf")
        || mime.contains("opentype")
        || a.codec.as_deref() == Some("otf")
    {
        "font/otf"
    } else {
        "font/ttf"
    }
}

/// One attachment (a font) of a file, extracted once into the cache.
async fn attachment(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, source, index)): Path<(JfId, JfId, i32)>,
    req: axum::extract::Request,
) -> ApiResult<Response> {
    let v = viewer(&auth, None)?;
    let requested = visible_item(&s, &v, id).await?;
    let item = if source == id {
        requested
    } else {
        let other = visible_item(&s, &v, source).await?;
        let group = |i: &Item| i.primary_version_id.unwrap_or(i.id);
        if group(&other) != group(&requested) {
            return Err(ApiError::NotFound);
        }
        other
    };
    let path = PathBuf::from(item.path.ok_or(ApiError::NotFound)?);
    let dir = jf_subtitles::fonts::fonts_dir(
        &s.config.ffmpeg,
        &s.config.ffprobe,
        &s.config.cache_dir,
        &path,
    )
    .await
    .ok()
    .flatten()
    .ok_or(ApiError::NotFound)?;
    let prefix = format!("{index}-");
    let mut rd = tokio::fs::read_dir(&dir)
        .await
        .map_err(|_| ApiError::NotFound)?;
    while let Ok(Some(e)) = rd.next_entry().await {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) || name == format!("attachment-{index}.ttf") {
            let mut resp = crate::routes::playback::serve_file(e.path(), req, false).await?;
            let mime = if name.to_ascii_lowercase().ends_with(".otf") {
                "font/otf"
            } else if name.to_ascii_lowercase().ends_with(".woff2") {
                "font/woff2"
            } else {
                "font/ttf"
            };
            resp.headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            return Ok(resp);
        }
    }
    Err(ApiError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64() {
        assert_eq!(decode_base64("SGVsbG8=").unwrap(), b"Hello");
        assert_eq!(decode_base64("SGVs\nbG8h").unwrap(), b"Hello!");
        assert_eq!(decode_base64("SGk").unwrap(), b"Hi");
        assert!(decode_base64("S").is_none());
        assert!(decode_base64("**").is_none());
    }

    #[test]
    fn file_names() {
        let v = FsPath::new("/m/Movie (2000)/Movie (2000).mkv");
        assert_eq!(
            subtitle_file_name(v, "eng", true, false, "srt").unwrap(),
            PathBuf::from("/m/Movie (2000)/Movie (2000).eng.forced.srt")
        );
        assert_eq!(
            subtitle_file_name(v, "../x", false, true, "s/rt").unwrap(),
            PathBuf::from("/m/Movie (2000)/Movie (2000).x.sdh.srt")
        );
    }
}
