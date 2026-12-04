//! Lyrics: `/Audio/{id}/Lyrics`, remote search and download (LRCLIB),
//! upload and delete.
//!
//! A track's lyrics come from, in order: a lyrics file next to it, lyrics
//! embedded in its tags, lyrics stored earlier (downloaded or uploaded),
//! and finally a LRCLIB lookup, whose result (or miss) is stored.

use std::path::PathBuf;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::Item;
use jf_music::lrclib::Record;
use jf_music::lyrics::{Lyrics, parse};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::{ApiError, ApiResult};
use crate::routes::items::{viewer, visible_item};
use crate::state::AppState;

/// How long a LRCLIB miss is remembered before asking again.
const RETRY_MISS_DAYS: i64 = 30;
const PROVIDER: &str = "LrcLib";

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/audio/{id}/lyrics",
            get(lyrics).post(upload).delete(remove),
        )
        .route("/audio/{id}/remotesearch/lyrics", get(search))
        .route("/audio/{id}/remotesearch/lyrics/{lyric_id}", post(download))
        .route("/providers/lyrics/{lyric_id}", get(provider_lyrics))
}

async fn track(s: &AppState, auth: &Authed, id: JfId) -> ApiResult<Item> {
    let v = viewer(auth, None)?;
    let item = visible_item(s, &v, id).await?;
    if item.kind != ItemKind::Audio {
        return Err(ApiError::NotFound);
    }
    Ok(item)
}

/// Lyrics from the track's own files: a sidecar, else embedded tags.
async fn local(item: &Item) -> Option<String> {
    if let Some(p) = &item.lyric_path
        && let Ok(text) = tokio::fs::read_to_string(p).await
        && !text.trim().is_empty()
    {
        return Some(text);
    }
    let embedded = item
        .metadata
        .get("HasEmbeddedLyrics")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let path = item.path.clone()?;
    if !embedded {
        return None;
    }
    tokio::task::spawn_blocking(move || jf_music::tags::embedded_lyrics(&PathBuf::from(path)))
        .await
        .ok()
        .flatten()
}

fn first_name(item: &Item, key: &str) -> Option<String> {
    item.metadata
        .get(key)
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// What LRCLIB matches a track by.
fn signature(item: &Item) -> Option<(String, String, Option<String>, Option<f64>)> {
    let artist = first_name(item, "Artists").or_else(|| first_name(item, "AlbumArtists"))?;
    let album = item
        .metadata
        .get("Album")
        .and_then(Value::as_str)
        .map(str::to_owned);
    #[allow(clippy::cast_precision_loss)]
    let secs = item.run_time_ticks.map(|t| t as f64 / 10_000_000.0);
    Some((artist, item.name.clone(), album, secs))
}

/// Lyrics for a track from any source, looking LRCLIB up if needed.
pub(crate) async fn lyrics_for_track(s: &AppState, item: &Item) -> ApiResult<Option<Lyrics>> {
    if let Some(text) = local(item).await {
        return Ok(Some(parse(&text)));
    }
    if let Some(stored) = s.db.stored_lyrics(item.id).await? {
        if let Some(text) = stored.content {
            return Ok(Some(parse(&text)));
        }
        let age = chrono::Utc::now() - stored.fetched_at;
        if age < chrono::Duration::days(RETRY_MISS_DAYS) {
            return Ok(None);
        }
    }
    let (Some(client), Some((artist, title, album, secs))) = (&s.lrclib, signature(item)) else {
        return Ok(None);
    };
    match client.get(&artist, &title, album.as_deref(), secs).await {
        Ok(found) => {
            let content = found.as_ref().and_then(Record::content);
            let remote_id = found.as_ref().map(|r| r.id.to_string());
            s.db.store_lyrics(item.id, "lrclib", remote_id.as_deref(), content)
                .await?;
            Ok(content.map(parse))
        }
        Err(e) => {
            // Not stored: try again next time.
            tracing::warn!(item = %item.id, error = %e, "LRCLIB lookup");
            Ok(None)
        }
    }
}

/// `GET /Audio/{id}/Lyrics`.
async fn lyrics(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
) -> ApiResult<Json<Lyrics>> {
    let item = track(&s, &auth, id).await?;
    lyrics_for_track(&s, &item)
        .await?
        .map(Json)
        .ok_or(ApiError::NotFound)
}

/// Upstream's `LyricManagement` policy: admins, or users allowed to
/// manage lyrics.
fn require_admin(auth: &Authed) -> ApiResult<()> {
    if auth.is_admin() || crate::policy::allows(auth, "EnableLyricManagement") {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

/// `POST /Audio/{id}/Lyrics?fileName=`: the body is LRC or plain text.
async fn upload(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
    body: String,
) -> ApiResult<Json<Lyrics>> {
    require_admin(&auth)?;
    let item = track(&s, &auth, id).await?;
    if body.trim().is_empty() {
        return Err(ApiError::BadRequest("no lyrics in the body".into()));
    }
    s.db.store_lyrics(item.id, "upload", None, Some(&body))
        .await?;
    Ok(Json(parse(&body)))
}

/// `DELETE /Audio/{id}/Lyrics`: forget downloaded or uploaded lyrics.
/// Lyrics files on disk are left alone.
async fn remove(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
) -> ApiResult<StatusCode> {
    require_admin(&auth)?;
    let item = track(&s, &auth, id).await?;
    if s.db.delete_stored_lyrics(item.id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::NotFound)
    }
}

fn remote_id(r: &Record) -> String {
    format!("lrclib-{}", r.id)
}

fn parse_remote_id(id: &str) -> Option<i64> {
    id.strip_prefix("lrclib-")?.parse().ok()
}

/// `RemoteLyricInfoDto`.
fn remote_info(r: &Record) -> Option<Value> {
    let mut l = parse(r.content()?);
    l.metadata.artist = l.metadata.artist.or_else(|| r.artist_name.clone());
    l.metadata.album = l.metadata.album.or_else(|| r.album_name.clone());
    l.metadata.title = l.metadata.title.or_else(|| r.track_name.clone());
    #[allow(clippy::cast_possible_truncation)]
    if l.metadata.length.is_none() {
        l.metadata.length = r.duration.map(|d| (d * 10_000_000.0) as i64);
    }
    Some(json!({
        "Id": remote_id(r),
        "ProviderName": PROVIDER,
        "Lyrics": l,
    }))
}

/// `GET /Audio/{id}/RemoteSearch/Lyrics`.
async fn search(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
) -> ApiResult<Json<Value>> {
    require_admin(&auth)?;
    let item = track(&s, &auth, id).await?;
    let (Some(client), Some((artist, title, _, _))) = (&s.lrclib, signature(&item)) else {
        return Ok(Json(json!([])));
    };
    let found = client
        .search(&artist, &title)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok(Json(found.iter().filter_map(remote_info).collect()))
}

async fn fetch_remote(s: &AppState, lyric_id: &str) -> ApiResult<Record> {
    let client = s.lrclib.as_ref().ok_or(ApiError::NotFound)?;
    let n = parse_remote_id(lyric_id).ok_or(ApiError::NotFound)?;
    client
        .by_id(n)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?
        .filter(|r| r.content().is_some())
        .ok_or(ApiError::NotFound)
}

/// `POST /Audio/{id}/RemoteSearch/Lyrics/{lyricId}`: use these lyrics.
async fn download(
    State(s): State<AppState>,
    auth: Authed,
    Path((id, lyric_id)): Path<(JfId, String)>,
) -> ApiResult<Json<Lyrics>> {
    require_admin(&auth)?;
    let item = track(&s, &auth, id).await?;
    let r = fetch_remote(&s, &lyric_id).await?;
    let content = r.content().unwrap_or_default();
    s.db.store_lyrics(item.id, "lrclib", Some(&r.id.to_string()), Some(content))
        .await?;
    Ok(Json(parse(content)))
}

/// `GET /Providers/Lyrics/{lyricId}`: preview remote lyrics.
async fn provider_lyrics(
    State(s): State<AppState>,
    auth: Authed,
    Path(lyric_id): Path<String>,
) -> ApiResult<Json<Lyrics>> {
    require_admin(&auth)?;
    let r = fetch_remote(&s, &lyric_id).await?;
    Ok(Json(parse(r.content().unwrap_or_default())))
}
