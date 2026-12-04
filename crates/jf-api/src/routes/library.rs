//! Library management (the dashboard's "Libraries" page), refreshes, and
//! the folder browser used to pick library paths.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_db::LibraryRecord;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{Admin, Authed};
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/library/virtualfolders",
            get(virtual_folders)
                .post(add_virtual_folder)
                .delete(remove_virtual_folder),
        )
        .route("/library/virtualfolders/name", post(rename_virtual_folder))
        .route(
            "/library/virtualfolders/paths",
            post(add_path).delete(remove_path),
        )
        .route(
            "/library/virtualfolders/libraryoptions",
            post(update_options),
        )
        .route("/library/refresh", post(refresh_all))
        // What Sonarr, Radarr and friends call after importing a file.
        .route("/library/media/updated", post(media_updated))
        .route("/library/movies/added", post(media_updated))
        .route("/library/movies/updated", post(media_updated))
        .route("/library/series/added", post(media_updated))
        .route("/library/series/updated", post(media_updated))
        .route("/items/{id}/refresh", post(refresh_item))
        .route("/environment/drives", get(drives))
        .route("/environment/directorycontents", get(directory_contents))
        .route(
            "/environment/defaultdirectorybrowser",
            get(|_: Admin| async { Json(json!({ "Path": null })) }),
        )
        .route("/environment/parentpath", get(parent_path))
        .route("/environment/validatepath", post(validate_path))
}

fn folder_info(state: &AppState, l: &LibraryRecord) -> Value {
    let mut options = l.options.clone();
    if !options.is_object() {
        options = json!({});
    }
    options["PathInfos"] = l.paths.iter().map(|p| json!({ "Path": p })).collect();
    // Trickplay switches not set on the library follow the server's.
    let on = state.config.trickplay.enabled;
    for (key, default) in [
        ("EnableTrickplayImageExtraction", on),
        ("ExtractTrickplayImagesDuringLibraryScan", on),
        ("SaveTrickplayWithMedia", false),
    ] {
        if options.get(key).is_none_or(Value::is_null) {
            options[key] = default.into();
        }
    }
    let running = state.refresher.is_running(l.id);
    json!({
        "Name": l.name,
        "Locations": l.paths,
        "CollectionType": l.collection_type,
        "LibraryOptions": options,
        "ItemId": l.id,
        "PrimaryImageItemId": l.id,
        "RefreshProgress": if running { json!(0.0) } else { Value::Null },
        "RefreshStatus": if running { "Active" } else { "Idle" },
    })
}

async fn virtual_folders(State(s): State<AppState>, _: Admin) -> ApiResult<Json<Value>> {
    let libs = s.db.libraries().await?;
    Ok(Json(libs.iter().map(|l| folder_info(&s, l)).collect()))
}

/// Start a refresh in the background; its outcome is logged.
pub fn spawn_refresh(state: &AppState, id: JfId) {
    let r = state.refresher.clone();
    tokio::spawn(async move {
        let _ = r.refresh_library(id).await;
    });
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct AddVirtualFolderBody {
    library_options: Option<Value>,
}

fn paths_from_options(options: Option<&Value>) -> Vec<String> {
    options
        .and_then(|o| o.get("PathInfos"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| p.get("Path")?.as_str().map(str::to_owned))
        .collect()
}

fn clean_path(p: &str) -> String {
    let t = p.trim();
    if t.len() > 1 {
        t.trim_end_matches('/').to_owned()
    } else {
        t.to_owned()
    }
}

async fn library_by_name(state: &AppState, name: &str) -> ApiResult<LibraryRecord> {
    state
        .db
        .libraries()
        .await?
        .into_iter()
        .find(|l| l.name.eq_ignore_ascii_case(name))
        .ok_or(ApiError::NotFound)
}

async fn add_virtual_folder(
    State(s): State<AppState>,
    _: Admin,
    q: Q,
    body: Option<Json<AddVirtualFolderBody>>,
) -> ApiResult<StatusCode> {
    let name = q
        .str("Name")
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| ApiError::BadRequest("name is required".into()))?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let mut paths: Vec<String> = q.list("Paths").iter().map(|p| clean_path(p)).collect();
    for p in paths_from_options(body.library_options.as_ref()) {
        let p = clean_path(&p);
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    for p in &paths {
        if !std::path::Path::new(p).is_dir() {
            return Err(ApiError::BadRequest(format!("{p} is not a folder")));
        }
    }
    let collection_type = q
        .str("CollectionType")
        .map(str::to_ascii_lowercase)
        .filter(|c| c != "mixed");
    // Collections live in the database and show as their own view once
    // there are any; a library of them would be an empty folder.
    if collection_type.as_deref() == Some("boxsets") {
        return Ok(StatusCode::NO_CONTENT);
    }
    let mut options = body.library_options.unwrap_or_else(|| json!({}));
    if let Some(o) = options.as_object_mut() {
        o.remove("PathInfos");
    }
    let lib =
        s.db.create_library(name, collection_type.as_deref(), &paths, &options)
            .await?;
    if q.bool("RefreshLibrary").unwrap_or(false) {
        spawn_refresh(&s, lib.id);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_virtual_folder(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<StatusCode> {
    let lib = library_by_name(&s, q.str("Name").unwrap_or_default()).await?;
    s.db.delete_library(lib.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rename_virtual_folder(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<StatusCode> {
    let lib = library_by_name(&s, q.str("Name").unwrap_or_default()).await?;
    let new = q
        .str("NewName")
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| ApiError::BadRequest("newName is required".into()))?;
    if !new.eq_ignore_ascii_case(&lib.name) && library_by_name(&s, new).await.is_ok() {
        return Err(ApiError::BadRequest(
            "a library with that name exists".into(),
        ));
    }
    s.db.rename_library(lib.id, new).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct MediaPathBody {
    name: Option<String>,
    path: Option<String>,
    path_info: Option<Value>,
}

async fn add_path(
    State(s): State<AppState>,
    _: Admin,
    q: Q,
    Json(b): Json<MediaPathBody>,
) -> ApiResult<StatusCode> {
    let lib = library_by_name(&s, b.name.as_deref().unwrap_or_default()).await?;
    let path = b
        .path
        .or_else(|| {
            b.path_info
                .as_ref()
                .and_then(|p| p.get("Path")?.as_str().map(str::to_owned))
        })
        .map(|p| clean_path(&p))
        .ok_or_else(|| ApiError::BadRequest("path is required".into()))?;
    if !std::path::Path::new(&path).is_dir() {
        return Err(ApiError::BadRequest(format!("{path} is not a folder")));
    }
    let mut paths = lib.paths.clone();
    if !paths.contains(&path) {
        paths.push(path);
    }
    s.db.update_library_paths(lib.id, &paths).await?;
    if q.bool("RefreshLibrary").unwrap_or(false) {
        spawn_refresh(&s, lib.id);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_path(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<StatusCode> {
    let lib = library_by_name(&s, q.str("Name").unwrap_or_default()).await?;
    let path = clean_path(q.str("Path").unwrap_or_default());
    let paths: Vec<String> = lib.paths.iter().filter(|p| **p != path).cloned().collect();
    s.db.update_library_paths(lib.id, &paths).await?;
    if q.bool("RefreshLibrary").unwrap_or(false) && !paths.is_empty() {
        spawn_refresh(&s, lib.id);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UpdateOptionsBody {
    id: JfId,
    library_options: Value,
}

async fn update_options(
    State(s): State<AppState>,
    _: Admin,
    Json(b): Json<UpdateOptionsBody>,
) -> ApiResult<StatusCode> {
    let lib = s.db.library(b.id).await?.ok_or(ApiError::NotFound)?;
    let mut options = b.library_options;
    if let Some(o) = options.as_object_mut() {
        o.remove("PathInfos");
    }
    s.db.update_library_options(lib.id, &options).await?;
    // Trickplay switched on: make tiles now. Kept beside the media or not:
    // move the existing ones.
    let flag = |o: &Value, k: &str| o.get(k).and_then(Value::as_bool);
    let on = s.config.trickplay.enabled;
    let enabled = |o: &Value| flag(o, "EnableTrickplayImageExtraction").unwrap_or(on);
    let beside = |o: &Value| flag(o, "SaveTrickplayWithMedia").unwrap_or(false);
    if enabled(&options) && !enabled(&lib.options) {
        s.trickplay.trigger();
    }
    if beside(&options) != beside(&lib.options) {
        let w = s.trickplay.clone();
        tokio::spawn(async move {
            if let Err(e) = w.move_pass().await {
                tracing::warn!(error = %e, "moving trickplay tiles failed");
            }
        });
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn refresh_all(State(s): State<AppState>, _: Admin) -> StatusCode {
    let r = s.refresher.clone();
    tokio::spawn(async move {
        r.refresh_all().await;
    });
    StatusCode::NO_CONTENT
}

/// A library scan is queued (one at a time) while a notification waits.
static SCAN_QUEUED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// New or changed media reported by a download manager. Upstream queues a
/// scan of the affected library; a scan here is incremental, so queue one
/// full scan. Notifications that arrive while one is queued fold into it,
/// and a scan already running is waited out so it can't miss the new file.
async fn media_updated(State(s): State<AppState>, _: Admin) -> StatusCode {
    use std::sync::atomic::Ordering;
    if SCAN_QUEUED.swap(true, Ordering::SeqCst) {
        return StatusCode::NO_CONTENT;
    }
    let r = s.refresher.clone();
    tokio::spawn(async move {
        // Let a burst of per-episode notifications arrive first.
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        while r.any_running() {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
        SCAN_QUEUED.store(false, Ordering::SeqCst);
        r.refresh_all().await;
    });
    StatusCode::NO_CONTENT
}

/// "Refresh metadata" on one item. A library rescans; anything else is
/// looked up again online, with what is inside it (a series' seasons and
/// episodes). Runs in the background.
///
/// Jellyfin Web's dialog sends `MetadataRefreshMode` and
/// `ImageRefreshMode` (`None`, `ValidationOnly`, `Default`,
/// `FullRefresh`) with `ReplaceAllMetadata` and `ReplaceAllImages`:
/// - metadata: `None`/`ValidationOnly` leave it alone; `ReplaceAllMetadata`
///   overwrites every unlocked field; otherwise only missing fields are
///   filled.
/// - images: `None`/`ValidationOnly` leave artwork alone; `FullRefresh`
///   with `ReplaceAllImages` drops downloaded, imported and uploaded art
///   and fetches a fresh set; otherwise missing types are filled.
async fn refresh_item(
    State(s): State<AppState>,
    _: Admin,
    Path(id): Path<JfId>,
    q: Q,
) -> ApiResult<StatusCode> {
    let item = s.db.item(id).await?.ok_or(ApiError::NotFound)?;
    // "Replace existing trickplay images": made again by the background
    // job, for this video or every video under it.
    if q.bool("RegenerateTrickplay").unwrap_or(false) {
        let n = s.db.regenerate_trickplay(item.id).await?;
        if n > 0 {
            s.trickplay.trigger();
        }
    }
    if item.kind == jf_core::item::ItemKind::CollectionFolder {
        spawn_refresh(&s, item.id);
        return Ok(StatusCode::NO_CONTENT);
    }
    let mode_of = |name: &str| {
        q.str(name)
            .map_or_else(|| "default".to_owned(), str::to_ascii_lowercase)
    };
    let metadata_mode = mode_of("MetadataRefreshMode");
    let image_mode = mode_of("ImageRefreshMode");
    let passive = |m: &str| m == "none" || m == "validationonly";
    let regenerate_trickplay = q.bool("RegenerateTrickplay").unwrap_or(false);
    // Neither asks for anything new.
    if passive(&metadata_mode) && passive(&image_mode) && !regenerate_trickplay {
        return Ok(StatusCode::NO_CONTENT);
    }
    let mode = if passive(&metadata_mode) {
        None
    } else if q.bool("ReplaceAllMetadata").unwrap_or(false) {
        Some(jf_db::RemoteMode::ReplaceAll)
    } else {
        Some(jf_db::RemoteMode::FillMissing)
    };
    let images = if passive(&image_mode) {
        jf_service::ImagePolicy::Skip
    } else if image_mode == "fullrefresh" && q.bool("ReplaceAllImages").unwrap_or(false) {
        jf_service::ImagePolicy::ReplaceAll
    } else {
        jf_service::ImagePolicy::FillMissing
    };
    let mut ids = vec![item.id];
    if item.is_folder {
        let (inside, _) =
            s.db.query_items(&jf_db::ItemQuery {
                parent_id: Some(item.id),
                recursive: true,
                ..jf_db::ItemQuery::default()
            })
            .await?;
        ids.extend(inside.into_iter().map(|i| i.id));
    }
    if regenerate_trickplay {
        // Drop the tiles (the generator would otherwise reuse them) and
        // queue the videos again.
        s.db.forget_trickplay(&ids).await?;
        let root = s.config.trickplay_dir();
        for id in &ids {
            let dir = jf_trickplay::item_dir(&root, *id);
            if let Err(e) = tokio::fs::remove_dir_all(&dir).await
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(dir = %dir.display(), error = %e, "removing trickplay tiles");
            }
        }
        s.trickplay.trigger();
    }
    if passive(&metadata_mode) && passive(&image_mode) {
        return Ok(StatusCode::NO_CONTENT);
    }
    let (r, hub, lib) = (s.refresher.clone(), s.hub.clone(), item.library_id);
    tokio::spawn(async move {
        match r.refresh_items_remote_with(&ids, mode, images).await {
            Ok(Some(counts)) => {
                if let Some(lib) = lib {
                    hub.library_changed(lib, &[], &counts.updated_ids, &[])
                        .await;
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "metadata refresh failed"),
        }
    });
    Ok(StatusCode::NO_CONTENT)
}

async fn drives(_: Admin) -> Json<Value> {
    Json(json!([{ "Name": "/", "Path": "/", "Type": "Directory" }]))
}

async fn directory_contents(_: Admin, q: Q) -> ApiResult<Json<Value>> {
    let path = q.str("Path").unwrap_or("/").to_owned();
    let files = q.bool("IncludeFiles").unwrap_or(false);
    let dirs = q.bool("IncludeDirectories").unwrap_or(true);
    let entries = tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(&path) else {
            return None;
        };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let is_dir = ft.is_dir()
                || (ft.is_symlink() && std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir()));
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || (is_dir && !dirs) || (!is_dir && !files) {
                continue;
            }
            out.push(json!({
                "Name": name,
                "Path": e.path().to_string_lossy(),
                "Type": if is_dir { "Directory" } else { "File" },
            }));
        }
        out.sort_by(|a, b| {
            a["Name"]
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .cmp(&b["Name"].as_str().unwrap_or_default().to_lowercase())
        });
        Some(out)
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))?
    .ok_or(ApiError::NotFound)?;
    Ok(Json(Value::Array(entries)))
}

async fn parent_path(_: Admin, q: Q) -> Json<Value> {
    let p = std::path::Path::new(q.str("Path").unwrap_or("/"));
    Json(json!(p.parent().map(|x| x.to_string_lossy().into_owned())))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct ValidatePathBody {
    path: Option<String>,
    is_file: Option<bool>,
}

async fn validate_path(_: Authed, Json(b): Json<ValidatePathBody>) -> StatusCode {
    let Some(p) = b.path else {
        return StatusCode::BAD_REQUEST;
    };
    let ok = match b.is_file {
        Some(true) => std::path::Path::new(&p).is_file(),
        Some(false) => std::path::Path::new(&p).is_dir(),
        None => std::path::Path::new(&p).exists(),
    };
    if ok {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}
