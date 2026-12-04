//! The rest of the admin dashboard: API keys, devices, server settings,
//! scheduled tasks, item editing and deletion, and the plugin/log pages
//! this server has nothing to show on.

use std::sync::OnceLock;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{EditField, EditValue, ItemEdit};
use serde_json::{Map, Value, json};

use crate::auth::{Admin, Authed, new_token};
use crate::dto::jf_date;
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::routes::items::{viewer, visible_item};
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    let empty_list = || async { Json(json!([])) };
    let empty_page =
        || async { Json(json!({ "Items": [], "TotalRecordCount": 0, "StartIndex": 0 })) };
    Router::new()
        .route("/auth/keys", get(api_keys).post(create_api_key))
        .route("/auth/keys/{key}", delete(delete_api_key))
        .route("/devices", get(devices).delete(delete_device))
        .route("/devices/info", get(device_info))
        .route(
            "/devices/options",
            get(device_options).post(set_device_options),
        )
        .route("/system/configuration", get(get_config).post(set_config))
        .route(
            "/system/configuration/{key}",
            get(get_named_config).post(set_named_config),
        )
        .route("/scheduledtasks", get(tasks))
        .route("/scheduledtasks/{id}", get(task))
        .route(
            "/scheduledtasks/running/{id}",
            post(run_task).delete(stop_task),
        )
        .route("/items/{id}", post(edit_item).delete(delete_item))
        .route("/items", delete(delete_items))
        .route("/plugins", get(empty_list))
        .route("/packages", get(empty_list))
        .route("/repositories", get(empty_list))
        .route("/system/logs", get(empty_list))
        .route("/system/activitylog/entries", get(empty_page))
}

// ---------------------------------------------------------------- API keys

async fn api_keys(State(s): State<AppState>, _: Admin) -> ApiResult<Json<Value>> {
    let items: Vec<Value> =
        s.db.api_keys()
            .await?
            .into_iter()
            .enumerate()
            .map(|(i, (token, name, created))| {
                json!({
                    "Id": i + 1,
                    "AccessToken": token,
                    "AppName": name,
                    "AppVersion": "",
                    "DeviceId": "",
                    "DeviceName": "",
                    "UserId": JfId::nil(),
                    "IsActive": true,
                    "DateCreated": jf_date(created),
                    "DateLastActivity": jf_date(created),
                })
            })
            .collect();
    let total = items.len();
    Ok(Json(
        json!({ "Items": items, "TotalRecordCount": total, "StartIndex": 0 }),
    ))
}

async fn create_api_key(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<StatusCode> {
    let app = q
        .str("App")
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| ApiError::BadRequest("app is required".into()))?;
    s.db.create_api_key(&new_token(), app).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_api_key(
    State(s): State<AppState>,
    _: Admin,
    Path(key): Path<String>,
) -> ApiResult<StatusCode> {
    s.db.delete_api_key(&key).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ----------------------------------------------------------------- Devices

/// One entry per device: its most recent session.
async fn device_list(s: &AppState) -> ApiResult<Vec<Value>> {
    let users: std::collections::HashMap<JfId, String> =
        s.db.users()
            .await?
            .into_iter()
            .map(|u| (u.id, u.name))
            .collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for sess in s.db.sessions_since(chrono::DateTime::UNIX_EPOCH).await? {
        if !seen.insert(sess.device_id.clone()) {
            continue;
        }
        out.push(json!({
            "Id": sess.device_id,
            "Name": sess.device_name,
            "CustomName": null,
            "AppName": sess.client,
            "AppVersion": sess.app_version,
            "LastUserId": sess.user_id,
            "LastUserName": users.get(&sess.user_id),
            "DateLastActivity": jf_date(sess.last_used_at),
            "Capabilities": { "PlayableMediaTypes": [], "SupportedCommands": [] },
            "IconUrl": null,
        }));
    }
    Ok(out)
}

async fn devices(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<Json<Value>> {
    let mut items = device_list(&s).await?;
    if let Some(u) = q.id("UserId")? {
        items.retain(|d| d["LastUserId"] == json!(u));
    }
    let total = items.len();
    Ok(Json(
        json!({ "Items": items, "TotalRecordCount": total, "StartIndex": 0 }),
    ))
}

async fn device_info(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<Json<Value>> {
    let id = q.str("Id").ok_or(ApiError::NotFound)?;
    device_list(&s)
        .await?
        .into_iter()
        .find(|d| d["Id"] == id)
        .map(Json)
        .ok_or(ApiError::NotFound)
}

async fn device_options(_: Admin, q: Q) -> ApiResult<Json<Value>> {
    let id = q.str("Id").ok_or(ApiError::NotFound)?;
    Ok(Json(json!({ "DeviceId": id, "CustomName": null })))
}

async fn set_device_options(_: Admin) -> StatusCode {
    // Custom device names aren't stored yet.
    StatusCode::NO_CONTENT
}

/// Sign a device out (the dashboard's "delete device").
async fn delete_device(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<StatusCode> {
    let id = q
        .str("Id")
        .ok_or_else(|| ApiError::BadRequest("id is required".into()))?;
    for t in s.db.delete_device(id).await? {
        s.hub.close_session(&crate::hub::session_id(&t)).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------- Configuration

/// `ServerConfiguration` with the fields this server uses; anything the
/// dashboard saves is kept and handed back.
fn default_config() -> Value {
    json!({
        "LogFileRetentionDays": 3,
        "IsStartupWizardCompleted": true,
        "EnableMetrics": false,
        "EnableNormalizedItemByNameIds": true,
        "IsPortAuthorized": true,
        "QuickConnectAvailable": true,
        "EnableCaseSensitiveItemIds": true,
        "DisableLiveTvChannelUserDataName": true,
        "MetadataPath": "",
        "PreferredMetadataLanguage": "en",
        "MetadataCountryCode": "US",
        "SortReplaceCharacters": [".", "+", "%"],
        "SortRemoveCharacters": [",", "&", "-", "{", "}", "'"],
        "SortRemoveWords": ["the", "a", "an"],
        "MinResumePct": 5,
        "MaxResumePct": 90,
        "MinResumeDurationSeconds": 300,
        "MinAudiobookResume": 5,
        "MaxAudiobookResume": 5,
        "InactiveSessionThreshold": 0,
        "LibraryMonitorDelay": 60,
        "LibraryUpdateDuration": 30,
        "ImageSavingConvention": "Legacy",
        "MetadataOptions": [],
        "SkipDeserializationForBasicTypes": true,
        "ServerName": "",
        "UICulture": "en-US",
        "SaveMetadataHidden": false,
        "ContentTypes": [],
        "RemoteClientBitrateLimit": 0,
        "EnableFolderView": false,
        "EnableGroupingIntoCollections": false,
        "DisplaySpecialsWithinSeasons": true,
        "CodecsUsed": [],
        "PluginRepositories": [],
        "EnableExternalContentInSuggestions": true,
        "ImageExtractionTimeoutMs": 0,
        "PathSubstitutions": [],
        "EnableSlowResponseWarning": true,
        "SlowResponseThresholdMs": 500,
        "CorsHosts": ["*"],
        "ActivityLogRetentionDays": 30,
        "LibraryScanFanoutConcurrency": 0,
        "LibraryMetadataRefreshConcurrency": 0,
        "RemoveOldPlugins": false,
        "AllowClientLogUpload": true,
        "DummyChapterDuration": 0,
        "ChapterImageResolution": "MatchSource",
        "ParallelImageEncodingLimit": 0,
        "CastReceiverApplications": [],
        "TrickplayOptions": {},
    })
}

fn overlay(mut base: Value, top: &Value) -> Value {
    if let (Some(b), Some(t)) = (base.as_object_mut(), top.as_object()) {
        for (k, v) in t {
            b.insert(k.clone(), v.clone());
        }
    }
    base
}

async fn get_config(State(s): State<AppState>, _: Admin) -> ApiResult<Json<Value>> {
    let stored = s.db.config_document("server").await?.unwrap_or_default();
    let settings = s.settings().await;
    let mut v = overlay(default_config(), &stored);
    v["ServerName"] = settings.server_name.into();
    // What the trickplay job runs with; set in the [trickplay] table.
    let t = &s.config.trickplay;
    v["TrickplayOptions"] = json!({
        "EnableHwAcceleration": t.hw_decode,
        "EnableHwEncoding": false,
        "EnableKeyFrameOnlyExtraction": t.keyframes_only,
        "ScanBehavior": "NonBlocking",
        "ProcessPriority": "Idle",
        "Interval": t.interval_ms.max(1000),
        "WidthResolutions": t.widths,
        "TileWidth": t.tile_width,
        "TileHeight": t.tile_height,
        "Qscale": t.jpeg_qscale,
        "JpegQuality": 90,
        "ProcessThreads": 0,
    });
    v["UICulture"] = settings.ui_culture.into();
    v["PreferredMetadataLanguage"] = settings.preferred_metadata_language.into();
    v["MetadataCountryCode"] = settings.metadata_country_code.into();
    v["IsStartupWizardCompleted"] = settings.startup_wizard_completed.into();
    v["CachePath"] = s.config.cache_dir.to_string_lossy().into_owned().into();
    Ok(Json(v))
}

async fn set_config(
    State(s): State<AppState>,
    _: Admin,
    Json(body): Json<Value>,
) -> ApiResult<StatusCode> {
    if !body.is_object() {
        return Err(ApiError::BadRequest(
            "expected a ServerConfiguration".into(),
        ));
    }
    let text = |k: &str| {
        body[k]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    let (name, culture, lang, country) = (
        text("ServerName"),
        text("UICulture"),
        text("PreferredMetadataLanguage"),
        text("MetadataCountryCode"),
    );
    s.update_settings(|st| {
        if let Some(v) = name {
            st.server_name = v;
        }
        if let Some(v) = culture {
            st.ui_culture = v;
        }
        if let Some(v) = lang {
            st.preferred_metadata_language = v;
        }
        if let Some(v) = country {
            st.metadata_country_code = v;
        }
    })
    .await?;
    s.db.save_config_document("server", &body).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Named sections (`network`, `encoding`, `metadata`, `branding`, ...).
/// Stored as given; sections other threads own read their own keys.
fn config_key(key: &str) -> ApiResult<String> {
    if key.is_empty()
        || key.len() > 64
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(ApiError::BadRequest("bad configuration key".into()));
    }
    Ok(key.to_ascii_lowercase())
}

async fn get_named_config(
    State(s): State<AppState>,
    _: Admin,
    Path(key): Path<String>,
) -> ApiResult<Json<Value>> {
    let key = config_key(&key)?;
    let stored = s.db.config_document(&key).await?;
    if key == "network" {
        // The networking page reads every field; with `{}` it showed
        // "undefined" in its inputs and saved them back.
        let mut doc = network_defaults(&s).await;
        if let (Some(d), Some(Value::Object(st))) = (doc.as_object_mut(), stored) {
            d.extend(st);
        }
        return Ok(Json(doc));
    }
    Ok(Json(stored.unwrap_or_else(|| json!({}))))
}

/// The network settings jellyfin-rs actually runs with, in Jellyfin's
/// `NetworkConfiguration` shape.
async fn network_defaults(s: &AppState) -> Value {
    let port = s.config.bind.port();
    json!({
        "BaseUrl": s.config.base_url,
        "EnableHttps": false,
        "RequireHttps": false,
        "CertificatePath": "",
        "CertificatePassword": "",
        "InternalHttpPort": port,
        "InternalHttpsPort": 8920,
        "PublicHttpPort": port,
        "PublicHttpsPort": 8920,
        "AutoDiscovery": false,
        "EnableUPnP": false,
        "EnableIPv4": true,
        "EnableIPv6": false,
        "EnableRemoteAccess": s.settings().await.enable_remote_access,
        "LocalNetworkSubnets": [],
        "LocalNetworkAddresses": [],
        "KnownProxies": s.config.known_proxies.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "IgnoreVirtualInterfaces": true,
        "VirtualInterfaceNames": ["veth"],
        "EnablePublishedServerUriByRequest": false,
        "PublishedServerUriBySubnet": [],
        "RemoteIPFilter": [],
        "IsRemoteIPFilterBlacklist": false,
    })
}

async fn set_named_config(
    State(s): State<AppState>,
    _: Admin,
    Path(key): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<StatusCode> {
    let key = config_key(&key)?;
    if key == "server" {
        return Err(ApiError::BadRequest("use /System/Configuration".into()));
    }
    if key == crate::routes::WEBHOOK_CONFIG {
        let config: jf_webhook::WebhookConfig = serde_json::from_value(body.clone())
            .map_err(|e| ApiError::BadRequest(format!("webhook settings: {e}")))?;
        s.db.save_config_document(&key, &body).await?;
        s.webhooks.set_config(config).await;
        return Ok(StatusCode::NO_CONTENT);
    }
    s.db.save_config_document(&key, &body).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --------------------------------------------------------- Scheduled tasks

/// The scan task's id.
fn scan_task_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| JfId::for_item("", "RefreshMediaLibraryTask", false).to_n())
}

/// The trickplay task's id.
fn trickplay_task_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| JfId::for_item("", "TrickplayImagesTask", false).to_n())
}

/// The task that moves tile sets to where their library keeps them.
fn trickplay_move_task_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| JfId::for_item("", "TrickplayMoveImagesTask", false).to_n())
}

fn trickplay_move_task(s: &AppState) -> Value {
    json!({
        "Name": "Migrate Trickplay Image Location",
        "State": if s.trickplay.moving() { "Running" } else { "Idle" },
        "Id": trickplay_move_task_id(),
        "Key": "MoveTrickplayImages",
        "Category": "Library",
        "Description": "Move trickplay files according to the library settings.",
        "IsHidden": false,
        "Triggers": [],
    })
}

fn scan_task(s: &AppState) -> Value {
    let running = s.refresher.any_running();
    json!({
        "Name": "Scan Media Library",
        "State": if running { "Running" } else { "Idle" },
        "Id": scan_task_id(),
        "Key": "RefreshLibrary",
        "Category": "Library",
        "Description": "Scans your media library for new files and refreshes metadata.",
        "IsHidden": false,
        "Triggers": [],
    })
}

fn trickplay_task(s: &AppState) -> Value {
    let p = s.trickplay.progress();
    let mut t = json!({
        "Name": "Generate Trickplay Images",
        "State": if p.running { "Running" } else { "Idle" },
        "Id": trickplay_task_id(),
        "Key": "RefreshTrickplayImages",
        "Category": "Library",
        "Description": "Creates trickplay previews for videos in enabled libraries.",
        "IsHidden": false,
        "Triggers": [],
    });
    if let Some(pct) = p.percent {
        t["CurrentProgressPercentage"] = pct.into();
    }
    t
}

/// The tasks the dashboard can run here.
pub(crate) fn task_list(s: &AppState) -> Value {
    json!([scan_task(s), trickplay_task(s), trickplay_move_task(s)])
}

async fn tasks(State(s): State<AppState>, _: Admin) -> Json<Value> {
    Json(task_list(&s))
}

async fn task(
    State(s): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if id == scan_task_id() {
        Ok(Json(scan_task(&s)))
    } else if id == trickplay_task_id() {
        Ok(Json(trickplay_task(&s)))
    } else if id == trickplay_move_task_id() {
        Ok(Json(trickplay_move_task(&s)))
    } else {
        Err(ApiError::NotFound)
    }
}

async fn run_task(
    State(s): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    if id == scan_task_id() {
        let r = s.refresher.clone();
        tokio::spawn(async move {
            r.refresh_all().await;
        });
    } else if id == trickplay_task_id() {
        s.trickplay.trigger();
    } else if id == trickplay_move_task_id() {
        let w = s.trickplay.clone();
        tokio::spawn(async move {
            if let Err(e) = w.move_pass().await {
                tracing::warn!(error = %e, "moving trickplay tiles failed");
            }
        });
    } else {
        return Err(ApiError::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn stop_task(
    State(s): State<AppState>,
    _: Admin,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    if id == trickplay_task_id() {
        s.trickplay.stop();
    } else if id != scan_task_id() && id != trickplay_move_task_id() {
        return Err(ApiError::NotFound);
    }
    // A scan finishes its current library; there's no cancel yet.
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------------- Items

fn date(v: &Value) -> Option<chrono::NaiveDate> {
    let s = v.as_str()?;
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|d| d.date_naive())
        .ok()
        .or_else(|| chrono::NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok())
}

fn strings(v: &Value) -> Option<Value> {
    let a = v.as_array()?;
    Some(Value::Array(
        a.iter()
            .filter_map(|x| {
                x.as_str()
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(Value::from)
            })
            .collect(),
    ))
}

/// Turns an editor value into a column value.
type Convert<'a> = dyn Fn(&Value) -> EditValue + 'a;

/// `POST /Items/{id}` from the metadata editor: a full `BaseItemDto`.
async fn edit_item(
    State(s): State<AppState>,
    Admin(auth): Admin,
    Path(id): Path<JfId>,
    Json(b): Json<Value>,
) -> ApiResult<StatusCode> {
    let v = viewer(&auth, None)?;
    let item = visible_item(&s, &v, id).await?;
    let mut metadata = Map::new();
    // A list the editor sent replaces the stored one; null clears it.
    for key in ["Genres", "Tags", "Studios"] {
        match b.get(key) {
            Some(Value::Null) => {
                metadata.insert(key.into(), Value::Null);
            }
            Some(v) => {
                if let Some(list) = strings(v) {
                    metadata.insert(key.into(), list);
                }
            }
            None => {}
        }
    }
    // Studios arrive as name/id pairs.
    if let Some(st) = b.get("Studios").and_then(Value::as_array)
        && st.iter().any(Value::is_object)
    {
        let names: Vec<Value> = st
            .iter()
            .filter_map(|x| x.get("Name").and_then(Value::as_str).map(Value::from))
            .collect();
        metadata.insert("Studios".into(), Value::Array(names));
    }
    match b.get("People") {
        Some(Value::Null) => {
            metadata.insert("People".into(), Value::Null);
        }
        Some(Value::Array(people)) => {
            let people: Vec<Value> = people
                .iter()
                .filter_map(|p| {
                    let name = p.get("Name")?.as_str()?.trim();
                    (!name.is_empty()).then(|| {
                        let mut o = json!({ "Name": name, "Type": p.get("Type").cloned().unwrap_or("Actor".into()) });
                        if let Some(r) = p.get("Role").and_then(Value::as_str) {
                            o["Role"] = r.into();
                        }
                        o
                    })
                })
                .collect();
            metadata.insert("People".into(), Value::Array(people));
        }
        _ => {}
    }
    // The ids sent are the whole set: one left out or blank is removed.
    let provider_ids = match b.get("ProviderIds") {
        Some(Value::Object(o)) => Some(
            o.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.trim().to_owned())))
                .filter(|(_, v)| !v.is_empty())
                .collect(),
        ),
        Some(Value::Null) => Some(std::collections::BTreeMap::new()),
        _ => None,
    };
    // Each field the editor sent is set, and a null or blank one cleared.
    let mut fields = Vec::new();
    let text = |v: &Value| match v.as_str().map(str::trim) {
        Some(t) if !t.is_empty() => EditValue::Text(t.to_owned()),
        _ => EditValue::Null,
    };
    let int = |v: &Value| v.as_i64().map_or(EditValue::Null, EditValue::Int);
    let real = |v: &Value| v.as_f64().map_or(EditValue::Null, EditValue::Real);
    let day = |v: &Value| date(v).map_or(EditValue::Null, |d| EditValue::Text(d.to_string()));
    let tagline = |v: &Value| v.get(0).map_or(EditValue::Null, text);
    let conversions: [(&str, EditField, &Convert); 12] = [
        ("OriginalTitle", EditField::OriginalTitle, &text),
        ("ForcedSortName", EditField::ForcedSortName, &text),
        ("Overview", EditField::Overview, &text),
        ("Taglines", EditField::Tagline, &tagline),
        ("OfficialRating", EditField::OfficialRating, &text),
        ("CommunityRating", EditField::CommunityRating, &real),
        ("CriticRating", EditField::CriticRating, &real),
        ("ProductionYear", EditField::ProductionYear, &int),
        ("PremiereDate", EditField::PremiereDate, &day),
        ("EndDate", EditField::EndDate, &day),
        ("IndexNumber", EditField::IndexNumber, &int),
        ("ParentIndexNumber", EditField::ParentIndexNumber, &int),
    ];
    for (key, field, convert) in conversions {
        if let Some(v) = b.get(key) {
            fields.push((field, convert(v)));
        }
    }
    // The editor's choices become the locks.
    let locked_fields: Vec<String> = if b.get("LockData").and_then(Value::as_bool) == Some(true) {
        vec!["All".into()]
    } else {
        b.get("LockedFields")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let edit = ItemEdit {
        name: b.get("Name").and_then(Value::as_str).map(str::to_owned),
        fields,
        metadata,
        provider_ids,
        locked_fields,
    };
    s.db.edit_item(item.id, &edit).await?;
    if let Some(lib) = item.library_id {
        s.hub.library_changed(lib, &[], &[item.id], &[]).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Only collections can be deleted: deleting media would remove files
/// from disk, which this server never does.
async fn delete_item(
    State(s): State<AppState>,
    auth: Authed,
    Path(id): Path<JfId>,
) -> ApiResult<StatusCode> {
    check_deletable(&s, &auth, id).await?;
    delete_checked(&s, &auth, id).await
}

/// `DELETE /Items?Ids=`: several at once. Nothing is deleted unless every
/// one may be.
async fn delete_items(State(s): State<AppState>, auth: Authed, q: Q) -> ApiResult<StatusCode> {
    let ids = q.ids("Ids");
    if ids.is_empty() {
        return Err(ApiError::BadRequest("Ids is required".into()));
    }
    for id in &ids {
        check_deletable(&s, &auth, *id).await?;
    }
    for id in ids {
        delete_checked(&s, &auth, id).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Users may delete their own playlists; admins also collections.
async fn check_deletable(s: &AppState, auth: &Authed, id: JfId) -> ApiResult<()> {
    if crate::routes::playlists::is_playlist(s, id).await? {
        return crate::routes::playlists::check_owned(s, auth, id).await;
    }
    if !auth.is_admin() {
        return Err(ApiError::Forbidden);
    }
    let v = viewer(auth, None)?;
    let item = visible_item(s, &v, id).await?;
    if item.kind != ItemKind::BoxSet {
        return Err(ApiError::BadRequest(
            "only collections can be deleted; remove media files on disk instead".into(),
        ));
    }
    Ok(())
}

async fn delete_checked(s: &AppState, auth: &Authed, id: JfId) -> ApiResult<StatusCode> {
    if crate::routes::playlists::is_playlist(s, id).await? {
        return crate::routes::playlists::delete_owned(s, auth, id).await;
    }
    let v = viewer(auth, None)?;
    let item = visible_item(s, &v, id).await?;
    s.db.delete_collection(id).await?;
    if let Some(lib) = item.library_id {
        s.hub.library_changed(lib, &[], &[], &[id]).await;
    }
    Ok(StatusCode::NO_CONTENT)
}
