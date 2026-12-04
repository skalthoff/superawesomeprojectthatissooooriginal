//! Lookups the dashboard and the item editors ask for before they draw.
//! Each was a 404 that left a dialog or page empty or broken in Jellyfin
//! Web: the metadata editor, the image editor, the library dialog, the
//! user editor, the home-screen settings and the dashboard's storage card.

use std::path::Path as FsPath;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_core::localization;
use serde_json::{Value, json};

use crate::auth::{Admin, Authed};
use crate::error::ApiResult;
use crate::query::Q;
use crate::routes::items::{viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/providers", get(auth_providers))
        .route("/auth/passwordresetproviders", get(reset_providers))
        .route("/system/info/storage", get(storage))
        .route("/libraries/availableoptions", get(library_options))
        .route(
            "/system/configuration/metadataoptions/default",
            get(default_metadata_options),
        )
        .route("/library/physicalpaths", get(physical_paths))
        .route("/getutctime", get(utc_time))
        .route("/userviews/groupingoptions", get(grouping_options))
        .route("/users/{uid}/groupingoptions", get(user_grouping_options))
        .route("/items/{id}/metadataeditor", get(metadata_editor))
        .route("/items/{id}/externalidinfos", get(external_id_infos))
        .route("/items/{id}/contenttype", post(set_content_type))
        .route("/items/{id}/remoteimages", get(remote_images))
        .route(
            "/items/{id}/remoteimages/providers",
            get(remote_image_providers),
        )
}

/// Jellyfin's US rating list, in `/Localization/ParentalRatings` shape.
pub(crate) fn parental_ratings() -> Value {
    static RATINGS: &str = include_str!("../../../jf-core/src/parental_ratings_us.json");
    serde_json::from_str(RATINGS).unwrap_or_else(|_| json!([]))
}

async fn auth_providers(_: Admin) -> Json<Value> {
    Json(json!([{
        "Name": "Default",
        "Id": "Jellyfin.Server.Implementations.Users.DefaultAuthenticationProvider",
    }]))
}

async fn reset_providers(_: Admin) -> Json<Value> {
    Json(json!([{
        "Name": "Default Password Reset Provider",
        "Id": "Jellyfin.Server.Implementations.Users.DefaultPasswordResetProvider",
    }]))
}

/// Free and used bytes of the file system holding `path`, from `df`.
async fn space(path: &str) -> (u64, u64) {
    let out = tokio::process::Command::new("df")
        .args(["-kP", path])
        .output()
        .await;
    let Ok(out) = out else { return (0, 0) };
    let text = String::from_utf8_lossy(&out.stdout);
    let cols: Vec<&str> = text
        .lines()
        .nth(1)
        .unwrap_or("")
        .split_whitespace()
        .collect();
    let num = |i: usize| cols.get(i).and_then(|c| c.parse::<u64>().ok()).unwrap_or(0) * 1024;
    (num(3), num(2))
}

async fn folder(path: &FsPath) -> Value {
    let p = path.to_string_lossy().into_owned();
    let (free, used) = space(&p).await;
    json!({
        "Path": p,
        "FreeSpace": free,
        "UsedSpace": used,
        "StorageType": "Fixed",
        "DeviceId": p,
    })
}

async fn storage(State(s): State<AppState>, _: Admin) -> ApiResult<Json<Value>> {
    let c = &s.config;
    let data = folder(&c.data_dir).await;
    let cache = folder(&c.cache_dir).await;
    let web = match &c.web_dir {
        Some(w) => folder(w).await,
        None => data.clone(),
    };
    let mut libraries = Vec::new();
    for l in s.db.libraries().await? {
        let mut folders = Vec::new();
        for p in &l.paths {
            folders.push(folder(FsPath::new(p)).await);
        }
        libraries.push(json!({ "Id": l.id, "Name": l.name, "Folders": folders }));
    }
    Ok(Json(json!({
        "ProgramDataFolder": data,
        "WebFolder": web,
        "ImageCacheFolder": cache,
        "CacheFolder": cache,
        "LogFolder": data,
        "InternalMetadataFolder": data,
        "TranscodingTempFolder": cache,
        "Libraries": libraries,
    })))
}

/// What the library dialog offers per content type. jellyfin-rs reads NFO
/// files and looks up TMDB (video) or MusicBrainz (music); the switches are
/// stored with the library and shown as Jellyfin shows them.
async fn library_options(_: Admin, q: Q) -> Json<Value> {
    let content = q
        .str("LibraryContentType")
        .unwrap_or("")
        .to_ascii_lowercase();
    let fetcher = |name: &str| json!({ "Name": name, "DefaultEnabled": true });
    let images = |types: &[&str]| -> Value {
        types
            .iter()
            .map(|t| json!({ "Type": t, "Limit": 1, "MinWidth": 0 }))
            .collect()
    };
    let video = |kind: &str| {
        json!({
            "Type": kind,
            "MetadataFetchers": [fetcher("TheMovieDb")],
            "SimilarItemProviders": [],
            "ImageFetchers": [fetcher("TheMovieDb"), fetcher("Screen Grabber")],
            "SupportedImageTypes": ["Primary", "Backdrop", "Logo", "Thumb"],
            "DefaultImageOptions": images(&["Primary", "Backdrop", "Logo", "Thumb"]),
        })
    };
    let music = |kind: &str| {
        json!({
            "Type": kind,
            "MetadataFetchers": [fetcher("MusicBrainz")],
            "SimilarItemProviders": [],
            "ImageFetchers": [fetcher("Cover Art Archive"), fetcher("Embedded Image Extractor")],
            "SupportedImageTypes": ["Primary", "Backdrop"],
            "DefaultImageOptions": images(&["Primary"]),
        })
    };
    let types: Vec<Value> = match content.as_str() {
        "movies" => vec![video("Movie")],
        "tvshows" => vec![video("Series"), video("Season"), video("Episode")],
        "music" => vec![music("MusicArtist"), music("MusicAlbum"), music("Audio")],
        "musicvideos" => vec![video("MusicVideo")],
        _ => vec![video("Movie"), video("Series"), video("Episode")],
    };
    Json(json!({
        "MetadataSavers": [{ "Name": "Nfo", "DefaultEnabled": false }],
        "MetadataReaders": [{ "Name": "Nfo", "DefaultEnabled": true }],
        "SubtitleFetchers": [],
        "LyricFetchers": [],
        "MediaSegmentProviders": [],
        "TypeOptions": types,
    }))
}

async fn default_metadata_options(_: Admin) -> Json<Value> {
    Json(json!({
        "DisabledMetadataSavers": [],
        "LocalMetadataReaderOrder": [],
        "DisabledMetadataFetchers": [],
        "MetadataFetcherOrder": [],
        "DisabledImageFetchers": [],
        "ImageFetcherOrder": [],
    }))
}

async fn physical_paths(State(s): State<AppState>, _: Admin) -> ApiResult<Json<Value>> {
    let mut paths: Vec<String> =
        s.db.libraries()
            .await?
            .into_iter()
            .flat_map(|l| l.paths)
            .collect();
    paths.sort();
    Ok(Json(json!(paths)))
}

async fn utc_time() -> Json<Value> {
    // .NET writes seven fractional digits; chrono's `%.7f` doesn't exist
    // (it panicked here), so pad microseconds.
    let now = format!("{}0Z", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.6f"));
    Json(json!({ "RequestReceptionTime": now, "ResponseTransmissionTime": now }))
}

/// Libraries the home screen can group ("Group into folders"): movies and
/// shows.
async fn grouping(s: &AppState) -> ApiResult<Json<Value>> {
    let items: Vec<Value> =
        s.db.libraries()
            .await?
            .into_iter()
            .filter(|l| {
                matches!(
                    l.collection_type.as_deref(),
                    Some("movies" | "tvshows") | None
                )
            })
            .map(|l| json!({ "Name": l.name, "Id": l.id }))
            .collect();
    Ok(Json(json!(items)))
}

async fn grouping_options(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    // Another user's options only for admins, as with every userId.
    viewer(&auth, q.id("UserId")?)?;
    grouping(&s).await
}

async fn user_grouping_options(
    State(s): State<AppState>,
    auth: Authed,
    Path(uid): Path<JfId>,
) -> ApiResult<Json<Value>> {
    viewer(&auth, Some(uid))?;
    grouping(&s).await
}

fn external_ids(kind: ItemKind) -> Value {
    let mb = |key: &str, ty: &str| json!({ "Name": "MusicBrainz", "Key": key, "Type": ty });
    match kind {
        ItemKind::Movie | ItemKind::Video | ItemKind::Trailer => json!([
            { "Name": "IMDb", "Key": "Imdb" },
            { "Name": "TheMovieDb", "Key": "Tmdb", "Type": "Movie" },
            { "Name": "TheMovieDb", "Key": "TmdbCollection", "Type": "BoxSet" },
        ]),
        ItemKind::Series => json!([
            { "Name": "IMDb", "Key": "Imdb" },
            { "Name": "TheMovieDb", "Key": "Tmdb", "Type": "Series" },
            { "Name": "TheTVDB", "Key": "Tvdb", "Type": "Series" },
        ]),
        ItemKind::Episode => json!([
            { "Name": "IMDb", "Key": "Imdb" },
            { "Name": "TheMovieDb", "Key": "Tmdb", "Type": "Episode" },
            { "Name": "TheTVDB", "Key": "Tvdb", "Type": "Episode" },
        ]),
        ItemKind::BoxSet => json!([{ "Name": "TheMovieDb", "Key": "Tmdb", "Type": "BoxSet" }]),
        ItemKind::Person => json!([
            { "Name": "IMDb", "Key": "Imdb", "Type": "Person" },
            { "Name": "TheMovieDb", "Key": "Tmdb", "Type": "Person" },
        ]),
        ItemKind::MusicArtist => json!([mb("MusicBrainzArtist", "Artist")]),
        ItemKind::MusicAlbum => json!([
            mb("MusicBrainzAlbum", "Album"),
            mb("MusicBrainzAlbumArtist", "AlbumArtist"),
            mb("MusicBrainzReleaseGroup", "ReleaseGroup"),
        ]),
        ItemKind::Audio => json!([
            mb("MusicBrainzAlbumArtist", "AlbumArtist"),
            mb("MusicBrainzAlbum", "Album"),
            mb("MusicBrainzArtist", "OtherArtist"),
            mb("MusicBrainzRecording", "Recording"),
            mb("MusicBrainzReleaseGroup", "ReleaseGroup"),
            mb("MusicBrainzTrack", "Track"),
        ]),
        _ => json!([]),
    }
}

async fn metadata_editor(
    State(s): State<AppState>,
    auth: Admin,
    Path(id): Path<JfId>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth.0, None)?;
    let item = visible_item(&s, &v, id).await?;
    let mut info = json!({
        "ParentalRatingOptions": parental_ratings(),
        "Countries": localization::countries(),
        "Cultures": localization::cultures(),
        "ExternalIdInfos": external_ids(item.kind),
        "ContentTypeOptions": [],
    });
    // A folder in a library without a content type (or one already set)
    // can be given one, as in Jellyfin.
    if item.is_folder && item.kind != ItemKind::CollectionFolder {
        let inherited = library_type(&s, &item).await?;
        let configured = match containing_folder(&item) {
            Some(p) => configured_type(&s, &p).await?,
            None => None,
        };
        if inherited.is_none() || configured.is_some() {
            let narrow = matches!(inherited.as_deref(), None | Some("tvshows" | "movies"));
            let options: Vec<Value> = CONTENT_TYPES
                .iter()
                .filter(|(_, v)| !narrow || matches!(*v, "" | "tvshows" | "movies"))
                .map(|(n, v)| json!({ "Name": n, "Value": v }))
                .collect();
            info["ContentTypeOptions"] = options.into();
            info["ContentType"] = json!(configured);
        }
    }
    Ok(Json(info))
}

/// What a folder can be set to show (Jellyfin's `GetContentTypeOptions`
/// for an item).
const CONTENT_TYPES: [(&str, &str); 7] = [
    ("Inherit", ""),
    ("Movies", "movies"),
    ("Music", "music"),
    ("Shows", "tvshows"),
    ("HomeVideos", "homevideos"),
    ("MusicVideos", "musicvideos"),
    ("Photos", "photos"),
];

/// Jellyfin's `ContainingFolderPath`: a folder's own path, a file's
/// directory.
fn containing_folder(item: &jf_db::Item) -> Option<String> {
    let p = item.path.as_deref()?;
    if item.is_folder {
        return Some(p.to_owned());
    }
    FsPath::new(p)
        .parent()
        .map(|d| d.to_string_lossy().into_owned())
}

/// The content type of the item's library, if it has one.
async fn library_type(s: &AppState, item: &jf_db::Item) -> ApiResult<Option<String>> {
    let Some(lib) = item.library_id else {
        return Ok(None);
    };
    Ok(s.db
        .libraries()
        .await?
        .into_iter()
        .find(|l| l.id == lib)
        .and_then(|l| l.collection_type)
        .filter(|t| !t.is_empty()))
}

/// The content type set for a folder path (`ServerConfiguration.ContentTypes`).
async fn configured_type(s: &AppState, path: &str) -> ApiResult<Option<String>> {
    let stored = s.db.config_document("server").await?.unwrap_or_default();
    Ok(stored["ContentTypes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| {
            p["Name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(path))
        })
        .and_then(|p| p["Value"].as_str())
        .filter(|v| !v.is_empty())
        .map(str::to_owned))
}

/// `POST /Items/{id}/ContentType?contentType=`: set (or, when empty,
/// clear) the content type of the item's folder. Kept in the server
/// configuration's `ContentTypes`, as Jellyfin keeps it.
async fn set_content_type(
    State(s): State<AppState>,
    auth: Admin,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth.0, None)?;
    let item = visible_item(&s, &v, id).await?;
    let Some(path) = containing_folder(&item) else {
        return Ok(StatusCode::NO_CONTENT);
    };
    let mut stored =
        s.db.config_document("server")
            .await?
            .unwrap_or_else(|| json!({}));
    if !stored.is_object() {
        stored = json!({});
    }
    let mut types: Vec<Value> = stored["ContentTypes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| {
            p["Name"]
                .as_str()
                .is_some_and(|n| !n.trim().is_empty() && !n.eq_ignore_ascii_case(&path))
        })
        .collect();
    if let Some(t) = q
        .str("ContentType")
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        types.push(json!({ "Name": path, "Value": t }));
    }
    stored["ContentTypes"] = types.into();
    s.db.save_config_document("server", &stored).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn external_id_infos(
    State(s): State<AppState>,
    auth: Admin,
    Path(id): Path<JfId>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth.0, None)?;
    let item = visible_item(&s, &v, id).await?;
    Ok(Json(external_ids(item.kind)))
}

/// The image editor's "search" tab. Remote image search is not wired up
/// yet; an empty list lets the dialog open and offer uploads.
async fn remote_images(
    State(s): State<AppState>,
    auth: Admin,
    Path(id): Path<JfId>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth.0, None)?;
    visible_item(&s, &v, id).await?;
    Ok(Json(
        json!({ "Images": [], "TotalRecordCount": 0, "Providers": [] }),
    ))
}

async fn remote_image_providers(
    State(s): State<AppState>,
    auth: Admin,
    Path(id): Path<JfId>,
) -> ApiResult<Json<Value>> {
    let v = viewer(&auth.0, None)?;
    visible_item(&s, &v, id).await?;
    Ok(Json(json!([])))
}
