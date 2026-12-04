//! The dashboard's Logs and Activity pages, and log files clients upload.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use jf_db::{ActivityQuery, ActivitySort};
use serde_json::{Value, json};

use crate::auth::{Admin, Authed};
use crate::dto::jf_date;
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::state::AppState;

/// Largest client log upload, as Jellyfin's 1 MB.
const MAX_CLIENT_LOG: usize = 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new().route("/clientlog/document", post(client_log))
}

fn file_mtime(m: &std::fs::Metadata) -> chrono::DateTime<chrono::Utc> {
    m.modified().map(chrono::DateTime::from).unwrap_or_default()
}

/// `GET /System/Logs`: the server's log files, newest first.
pub(crate) async fn list_logs(State(s): State<AppState>, _: Admin) -> Json<Value> {
    let dir = s.config.log_dir();
    let mut files: Vec<(
        chrono::DateTime<chrono::Utc>,
        chrono::DateTime<chrono::Utc>,
        String,
        u64,
    )> = tokio::task::spawn_blocking(move || {
        std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let ext = std::path::Path::new(&name).extension()?.to_str()?;
                if !matches!(ext.to_ascii_lowercase().as_str(), "log" | "txt") {
                    return None;
                }
                let m = e.metadata().ok().filter(std::fs::Metadata::is_file)?;
                let created = m
                    .created()
                    .map(chrono::DateTime::from)
                    .unwrap_or_else(|_| file_mtime(&m));
                Some((file_mtime(&m), created, name, m.len()))
            })
            .collect()
    })
    .await
    .unwrap_or_default();
    files.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    Json(Value::Array(
        files
            .into_iter()
            .map(|(m, c, name, size)| {
                json!({
                    "DateCreated": jf_date(c),
                    "DateModified": jf_date(m),
                    "Size": size,
                    "Name": name,
                })
            })
            .collect(),
    ))
}

/// `GET /System/Logs/Log?name=`: one log file as text. Only names listed
/// in the log directory are served.
pub(crate) async fn read_log(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<Response> {
    let name = q
        .str("name")
        .ok_or_else(|| ApiError::BadRequest("name is required".into()))?
        .to_owned();
    let dir = s.config.log_dir();
    let path = tokio::task::spawn_blocking(move || {
        std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .find(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&name))
            })
            .map(|e| e.path())
            .filter(|p| p.is_file())
    })
    .await
    .ok()
    .flatten()
    .ok_or(ApiError::NotFound)?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| ApiError::NotFound)?;
    let body = axum::body::Body::from_stream(tokio_util_stream(file));
    Ok(([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response())
}

fn tokio_util_stream(
    file: tokio::fs::File,
) -> impl futures_util::Stream<Item = std::io::Result<Vec<u8>>> {
    use tokio::io::AsyncReadExt;
    futures_util::stream::unfold(Some(file), |f| async move {
        let mut f = f?;
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(buf), Some(f)))
            }
            Err(e) => Some((Err(e), None)),
        }
    })
}

/// `POST /ClientLog/Document`: a client's own log, saved beside the
/// server's (when `AllowClientLogUpload` is on, as by default).
async fn client_log(State(s): State<AppState>, auth: Authed, body: Bytes) -> ApiResult<Response> {
    let stored = s.db.config_document("server").await?;
    if stored
        .as_ref()
        .and_then(|v| v.get("AllowClientLogUpload"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return Err(ApiError::Forbidden);
    }
    if body.len() > MAX_CLIENT_LOG {
        return Ok((
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("Payload must be less than {MAX_CLIENT_LOG} bytes"),
        )
            .into_response());
    }
    // Client-supplied, so only characters safe in a file name.
    let clean = |v: Option<&str>| -> String {
        v.unwrap_or("unknown")
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') {
                    c
                } else {
                    '-'
                }
            })
            .take(64)
            .collect()
    };
    let name = format!(
        "upload_{}_{}_{}_{}.log",
        clean(auth.client.client.as_deref()),
        clean(auth.client.version.as_deref()),
        chrono::Utc::now().format("%Y%m%d%H%M%S"),
        uuid::Uuid::new_v4().simple()
    );
    let dir = s.config.log_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    tokio::fs::write(dir.join(&name), &body)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(json!({ "FileName": name })).into_response())
}

fn activity_sort(name: &str) -> Option<ActivitySort> {
    Some(match name.to_ascii_lowercase().as_str() {
        "name" => ActivitySort::Name,
        "overiew" | "overview" => ActivitySort::Overview,
        "shortoverview" => ActivitySort::ShortOverview,
        "type" => ActivitySort::Type,
        "datecreated" => ActivitySort::DateCreated,
        "username" => ActivitySort::Username,
        "logseverity" => ActivitySort::LogSeverity,
        _ => return None,
    })
}

fn query_date(q: &Q, name: &str) -> ApiResult<Option<chrono::DateTime<chrono::Utc>>> {
    q.str(name)
        .map(|v| {
            chrono::DateTime::parse_from_rfc3339(v)
                .map(|d| d.with_timezone(&chrono::Utc))
                .or_else(|_| {
                    chrono::NaiveDateTime::parse_from_str(v, "%Y-%m-%dT%H:%M:%S%.f")
                        .map(|d| d.and_utc())
                })
                .or_else(|_| {
                    chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d")
                        .map(|d| d.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc())
                })
                .map_err(|_| ApiError::BadRequest(format!("invalid {name}")))
        })
        .transpose()
}

/// `GET /System/ActivityLog/Entries`, with Jellyfin's filters and sorts.
pub(crate) async fn activity_entries(
    State(s): State<AppState>,
    _: Admin,
    q: Q,
) -> ApiResult<Json<Value>> {
    let sorts = q.list("SortBy");
    let orders: Vec<bool> = q
        .list("SortOrder")
        .iter()
        .map(|o| !o.eq_ignore_ascii_case("descending"))
        .collect();
    let first_order = orders.first().copied().unwrap_or(true);
    let order = sorts
        .iter()
        .enumerate()
        .filter_map(|(i, by)| {
            activity_sort(by).map(|b| (b, orders.get(i).copied().unwrap_or(first_order)))
        })
        .collect();
    let query = ActivityQuery {
        start: q.int("StartIndex"),
        limit: q.int("Limit"),
        min_date: query_date(&q, "MinDate")?,
        max_date: query_date(&q, "MaxDate")?,
        has_user_id: q.bool("HasUserId"),
        name: q.str("Name").map(str::to_owned),
        overview: q.str("Overview").map(str::to_owned),
        short_overview: q.str("ShortOverview").map(str::to_owned),
        username: q.str("Username").map(str::to_owned),
        kind: q.str("Type").map(str::to_owned),
        item_id: q.id("ItemId")?.map(|i| i.to_n()),
        severity: q.str("Severity").map(str::to_owned),
        order,
    };
    let (rows, total) = s.db.activity(&query).await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|a| {
            let mut v = json!({
                "Id": a.id,
                "Name": a.name,
                "Type": a.kind,
                "Date": jf_date(a.date),
                "UserId": a.user_id.map_or_else(|| "00000000000000000000000000000000".to_owned(), |u| u.to_n()),
                "Severity": a.severity,
            });
            if let Some(o) = a.overview {
                v["Overview"] = o.into();
            }
            if let Some(o) = a.short_overview {
                v["ShortOverview"] = o.into();
            }
            if let Some(i) = a.item_id {
                v["ItemId"] = i.into();
            }
            v
        })
        .collect();
    Ok(Json(json!({
        "Items": items,
        "TotalRecordCount": total,
        "StartIndex": query.start.unwrap_or(0),
    })))
}
