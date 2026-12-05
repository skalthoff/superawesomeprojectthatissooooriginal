//! Playback Reporting: the plugin's `/user_usage_stats` reports, built from
//! the play log (this server's own plays and the plugin's imported
//! history), and the dashboard page that shows them.
//!
//! Every report takes `days`, an optional `endDate` (`yyyy-MM-dd`, the
//! viewer's local date) and `timezoneOffset`, the hours to add to UTC for
//! the viewer's local time.

use std::collections::{BTreeMap, HashMap};

use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Timelike, Utc};
use jf_core::id::JfId;
use jf_db::Play;
use serde_json::{Value, json};

use crate::auth::Admin;
use crate::error::{ApiError, ApiResult};
use crate::query::Q;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/user_usage_stats/type_filter_list", get(type_filter_list))
        .route("/user_usage_stats/user_list", get(user_list))
        .route("/user_usage_stats/user_activity", get(user_activity))
        .route("/user_usage_stats/playactivity", get(play_activity))
        .route("/user_usage_stats/hourlyreport", get(hourly))
        .route("/user_usage_stats/{kind}/breakdownreport", get(breakdown))
        .route(
            "/user_usage_stats/durationhistogramreport",
            get(duration_histogram),
        )
        .route("/user_usage_stats/gettvshowsreport", get(tv_shows))
        .route("/user_usage_stats/moviesreport", get(movies))
        .route("/user_usage_stats/{user}/{date}/getitems", get(user_day))
}

/// The time window a report covers, and how to show its times.
struct Window {
    /// Hours to add to UTC for the viewer's local time.
    offset: Duration,
    /// First and last local day.
    first: NaiveDate,
    last: NaiveDate,
}

impl Window {
    fn from_query(q: &Q) -> ApiResult<Self> {
        let offset = q
            .str("timezoneOffset")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|h| h.abs() <= 14.0)
            .unwrap_or(0.0);
        #[allow(clippy::cast_possible_truncation)]
        let offset = Duration::minutes((offset * 60.0).round() as i64);
        let days = q.int::<i64>("days").unwrap_or(7).clamp(1, 3660);
        let last = match q.str("endDate") {
            Some(d) => parse_date(d).ok_or(ApiError::BadRequest("endDate".into()))?,
            None => (Utc::now() + offset).date_naive(),
        };
        Ok(Self {
            offset,
            first: last - Duration::days(days - 1),
            last,
        })
    }

    fn local(&self, t: DateTime<Utc>) -> NaiveDateTime {
        t.naive_utc() + self.offset
    }

    async fn plays(&self, s: &AppState) -> ApiResult<Vec<Play>> {
        let from = self.first.and_hms_opt(0, 0, 0).unwrap_or_default() - self.offset;
        let to = (self.last + Duration::days(1))
            .and_hms_opt(0, 0, 0)
            .unwrap_or_default()
            - self.offset;
        Ok(s.db.plays_between(from.and_utc(), to.and_utc()).await?)
    }
}

/// `yyyy-MM-dd`, or a full date and time (only the date counts).
fn parse_date(s: &str) -> Option<NaiveDate> {
    let s = s.trim();
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

/// The `filter` list of item types; empty means every type.
fn type_filter(q: &Q) -> Vec<String> {
    q.list("filter")
        .into_iter()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect()
}

fn passes(filter: &[String], play: &Play) -> bool {
    filter.is_empty() || filter.contains(&play.item_type.to_ascii_lowercase())
}

async fn user_names(s: &AppState) -> ApiResult<HashMap<JfId, String>> {
    Ok(s.db
        .users()
        .await?
        .into_iter()
        .map(|u| (u.id, u.name))
        .collect())
}

/// The plugin's "1 week 2 days 3 hours" wording.
fn span_words(secs: i64) -> String {
    let mut out = String::new();
    let mut part = |n: i64, name: &str| {
        if n > 0 {
            out.push_str(&format!("{n} {name}{} ", if n > 1 { "s" } else { "" }));
        }
    };
    let days = secs / 86_400;
    part(days / 365, "year");
    part(days % 365 / 7, "week");
    part(days % 7, "day");
    part(secs / 3600 % 24, "hour");
    part(secs / 60 % 60, "minute");
    out
}

async fn type_filter_list(State(s): State<AppState>, _: Admin) -> ApiResult<Json<Value>> {
    let plays =
        s.db.plays_between(DateTime::UNIX_EPOCH, Utc::now() + Duration::days(1))
            .await?;
    let mut types: Vec<String> = plays.into_iter().map(|p| p.item_type).collect();
    types.sort();
    types.dedup();
    types.retain(|t| !t.is_empty());
    Ok(Json(json!(types)))
}

async fn user_list(State(s): State<AppState>, _: Admin) -> ApiResult<Json<Value>> {
    let users: Vec<Value> =
        s.db.users()
            .await?
            .into_iter()
            .map(|u| json!({"name": u.name, "id": u.id.to_string(), "in_list": false}))
            .collect();
    Ok(Json(json!(users)))
}

async fn user_activity(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<Json<Value>> {
    let w = Window::from_query(&q)?;
    let filter = type_filter(&q);
    let mut plays = w.plays(&s).await?;
    plays.retain(|p| passes(&filter, p));
    let names = user_names(&s).await?;
    // Per user: count, seconds, latest play.
    let mut per: HashMap<JfId, (i64, i64, &Play)> = HashMap::new();
    for p in &plays {
        let e = per.entry(p.user_id).or_insert((0, 0, p));
        e.0 += 1;
        e.1 += p.seconds;
        if p.at >= e.2.at {
            e.2 = p;
        }
    }
    let mut rows: Vec<_> = per.into_iter().collect();
    rows.sort_by_key(|a| std::cmp::Reverse(a.1.2.at));
    let now = Utc::now();
    let out: Vec<Value> = rows
        .into_iter()
        .map(|(user, (count, secs, last))| {
            let seen = span_words((now - last.at).num_seconds());
            let played = span_words(secs);
            json!({
                "latest_date": w.local(last.at).format("%Y-%m-%d %H:%M:%S").to_string(),
                "user_id": user.to_string(),
                "user_name": names.get(&user).cloned().unwrap_or_else(|| "Not Known".into()),
                "has_image": false,
                "total_count": count,
                "total_time": secs,
                "item_name": last.name,
                "client_name": last.client,
                "device_name": last.device,
                "last_seen": if seen.is_empty() { "just now".into() } else { seen },
                "total_play_time": if played.is_empty() { "< 1 minute".into() } else { played },
            })
        })
        .collect();
    Ok(Json(json!(out)))
}

async fn play_activity(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<Json<Value>> {
    let w = Window::from_query(&q)?;
    let filter = type_filter(&q);
    let by_time = q
        .str("dataType")
        .is_some_and(|t| t.eq_ignore_ascii_case("time"));
    let names = user_names(&s).await?;
    let empty: BTreeMap<String, i64> = w
        .first
        .iter_days()
        .take_while(|d| *d <= w.last)
        .map(|d| (d.format("%Y-%m-%d").to_string(), 0))
        .collect();
    let mut users: BTreeMap<JfId, BTreeMap<String, i64>> = BTreeMap::new();
    for p in w.plays(&s).await?.iter().filter(|p| passes(&filter, p)) {
        let day = w.local(p.at).format("%Y-%m-%d").to_string();
        let usage = users.entry(p.user_id).or_insert_with(|| empty.clone());
        if let Some(n) = usage.get_mut(&day) {
            *n += if by_time { p.seconds } else { 1 };
        }
    }
    let mut out: Vec<(String, Value)> = users
        .into_iter()
        .map(|(id, usage)| {
            let name = names
                .get(&id)
                .cloned()
                .unwrap_or_else(|| "Not Known".into());
            (
                name.to_lowercase(),
                json!({"user_id": id.to_string(), "user_name": name, "user_usage": usage}),
            )
        })
        .collect();
    out.push((
        "labels_user".into(),
        json!({"user_id": "labels_user", "user_name": "labels_user", "user_usage": empty}),
    ));
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Json(json!(
        out.into_iter().map(|(_, v)| v).collect::<Vec<_>>()
    )))
}

/// Seconds played in each hour of the week (`"<weekday>-<hour>"`, Sunday
/// is 0), a playback spread over the hours it ran.
async fn hourly(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<Json<Value>> {
    let w = Window::from_query(&q)?;
    let filter = type_filter(&q);
    let mut report: BTreeMap<String, i64> = (0..7)
        .flat_map(|d| (0..24).map(move |h| (format!("{d}-{h:02}"), 0)))
        .collect();
    for p in w.plays(&s).await?.iter().filter(|p| passes(&filter, p)) {
        // From when it began, as the plugin counts it.
        let mut at = w.local(p.started);
        let mut left = p.seconds;
        while left > 0 {
            let in_hour = i64::from(3600 - (at.minute() * 60 + at.second()));
            let used = left.min(in_hour);
            let key = format!("{}-{:02}", at.weekday().num_days_from_sunday(), at.hour());
            *report.entry(key).or_default() += used;
            left -= used;
            at += Duration::seconds(used);
        }
    }
    Ok(Json(json!(report)))
}

async fn breakdown(
    State(s): State<AppState>,
    _: Admin,
    Path(kind): Path<String>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let w = Window::from_query(&q)?;
    let names = user_names(&s).await?;
    let label = |p: &Play| -> String {
        match kind.to_ascii_lowercase().as_str() {
            "userid" => names
                .get(&p.user_id)
                .cloned()
                .unwrap_or_else(|| "unknown".into()),
            "itemtype" => p.item_type.clone(),
            "playbackmethod" => p.method.clone(),
            "clientname" => p.client.clone(),
            "devicename" => p.device.clone(),
            _ => String::new(),
        }
    };
    if !matches!(
        kind.to_ascii_lowercase().as_str(),
        "userid" | "itemtype" | "playbackmethod" | "clientname" | "devicename"
    ) {
        return Err(ApiError::BadRequest("breakdownType".into()));
    }
    let filter = type_filter(&q);
    let mut groups: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for p in w.plays(&s).await?.iter().filter(|p| passes(&filter, p)) {
        let e = groups.entry(label(p)).or_default();
        e.0 += 1;
        e.1 += p.seconds;
    }
    Ok(Json(json!(counted(groups))))
}

fn counted(groups: BTreeMap<String, (i64, i64)>) -> Vec<Value> {
    groups
        .into_iter()
        .map(|(label, (count, time))| json!({"label": label, "count": count, "time": time}))
        .collect()
}

/// Plays by length, in five minute blocks.
async fn duration_histogram(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<Json<Value>> {
    let w = Window::from_query(&q)?;
    let filter = type_filter(&q);
    let mut report: BTreeMap<i64, i64> = BTreeMap::new();
    for p in w.plays(&s).await?.iter().filter(|p| passes(&filter, p)) {
        *report.entry(p.seconds / 300).or_default() += 1;
    }
    if let Some(&max) = report.keys().next_back() {
        for b in 0..max {
            report.entry(b).or_default();
        }
    }
    let out: serde_json::Map<String, Value> = report
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.into()))
        .collect();
    Ok(Json(Value::Object(out)))
}

async fn tv_shows(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<Json<Value>> {
    let w = Window::from_query(&q)?;
    let filter = type_filter(&q);
    let mut groups: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for p in w.plays(&s).await?.iter().filter(|p| passes(&filter, p)) {
        if p.item_type == "Episode" {
            let e = groups
                .entry(p.series.clone().unwrap_or_default())
                .or_default();
            e.0 += 1;
            e.1 += p.seconds;
        }
    }
    Ok(Json(json!(counted(groups))))
}

async fn movies(State(s): State<AppState>, _: Admin, q: Q) -> ApiResult<Json<Value>> {
    let w = Window::from_query(&q)?;
    let filter = type_filter(&q);
    let mut groups: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for p in w.plays(&s).await?.iter().filter(|p| passes(&filter, p)) {
        if p.item_type == "Movie" {
            let e = groups.entry(p.name.clone()).or_default();
            e.0 += 1;
            e.1 += p.seconds;
        }
    }
    Ok(Json(json!(counted(groups))))
}

/// One user's plays on one local day.
async fn user_day(
    State(s): State<AppState>,
    _: Admin,
    Path((user, date)): Path<(String, String)>,
    q: Q,
) -> ApiResult<Json<Value>> {
    let user: JfId = user.parse().map_err(|_| ApiError::NotFound)?;
    let day = parse_date(&date).ok_or(ApiError::BadRequest("date".into()))?;
    let mut w = Window::from_query(&q)?;
    w.first = day;
    w.last = day;
    let filter = type_filter(&q);
    let out: Vec<Value> = w
        .plays(&s)
        .await?
        .into_iter()
        .filter(|p| p.user_id == user && passes(&filter, p))
        .map(|p| {
            json!({
                "Time": w.local(p.at).format("%-I:%M %p").to_string(),
                "Id": p.item_id.to_string(),
                "Name": p.name,
                "Type": p.item_type,
                "Client": p.client,
                "Method": p.method,
                "Device": p.device,
                "Duration": p.seconds.to_string(),
                "RowId": p.row_id.to_string(),
            })
        })
        .collect();
    Ok(Json(json!(out)))
}

// ------------------------------------------------------- dashboard page

const PAGE_NAME: &str = "playback_reporting";
const PAGE_HTML: &str = include_str!("../../web/playback_reporting.html");
const PAGE_JS: &str = include_str!("../../web/playback_reporting.js");
/// The plugin's id, so links to its page keep working.
const PLUGIN_ID: &str = "5c53438191a343cb907a35aa02eb9d2c";

/// The pages the dashboard lists under Plugins (`/web/ConfigurationPages`).
pub fn web_router() -> Router<AppState> {
    Router::new()
        .route("/web/ConfigurationPages", get(pages))
        .route("/web/configurationpages", get(pages))
        .route("/web/ConfigurationPage", get(page))
        .route("/web/configurationpage", get(page))
}

/// The per-user "Max resolution" page (`MaxStreamingHeight`).
const RES_NAME: &str = "streaming_resolution";
const RES_HTML: &str = include_str!("../../web/streaming_resolution.html");
const RES_JS: &str = include_str!("../../web/streaming_resolution.js");
const RES_ID: &str = "8d1f4c1e9b6a4e2fa3c55e0d7b21f6a4";

/// The Spotify and Tidal status page (redirect URLs, linked users).
const ST_NAME: &str = "spotify_tidal";
const ST_HTML: &str = include_str!("../../web/spotify_tidal.html");
const ST_JS: &str = include_str!("../../web/spotify_tidal.js");
const ST_ID: &str = "3e9a1c5d7f2b4a6c8e0d1f3a5b7c9e21";

async fn pages() -> Json<Value> {
    Json(json!([{
        "Name": PAGE_NAME,
        "DisplayName": "Playback Reporting",
        "EnableInMainMenu": true,
        "MenuSection": "server",
        "MenuIcon": "insert_chart",
        "PluginId": PLUGIN_ID,
    }, {
        "Name": RES_NAME,
        "DisplayName": "Streaming resolution",
        "EnableInMainMenu": true,
        "MenuSection": "server",
        "MenuIcon": "aspect_ratio",
        "PluginId": RES_ID,
    }, {
        "Name": ST_NAME,
        "DisplayName": "Spotify and Tidal",
        "EnableInMainMenu": true,
        "MenuSection": "server",
        "MenuIcon": "queue_music",
        "PluginId": ST_ID,
    }]))
}

async fn page(q: Q) -> Response {
    let name = q.str("name").unwrap_or_default();
    let html = "text/html; charset=utf-8";
    let js = "application/javascript; charset=utf-8";
    let (body, kind) = if name.eq_ignore_ascii_case(PAGE_NAME) {
        (PAGE_HTML, html)
    } else if name.eq_ignore_ascii_case(&format!("{PAGE_NAME}.js")) {
        (PAGE_JS, js)
    } else if name.eq_ignore_ascii_case(RES_NAME) {
        (RES_HTML, html)
    } else if name.eq_ignore_ascii_case(&format!("{RES_NAME}.js")) {
        (RES_JS, js)
    } else if name.eq_ignore_ascii_case(ST_NAME) {
        (ST_HTML, html)
    } else if name.eq_ignore_ascii_case(&format!("{ST_NAME}.js")) {
        (ST_JS, js)
    } else {
        return ApiError::NotFound.into_response();
    };
    ([(header::CONTENT_TYPE, kind)], body).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_read_like_the_plugin() {
        assert_eq!(span_words(0), "");
        assert_eq!(span_words(3 * 3600 + 120), "3 hours 2 minutes ");
        assert_eq!(span_words(9 * 86_400 + 60), "1 week 2 days 1 minute ");
    }

    #[test]
    fn dates_parse() {
        assert_eq!(
            parse_date("2026-12-03"),
            NaiveDate::from_ymd_opt(2026, 12, 3)
        );
        assert_eq!(
            parse_date("2026-12-03T10:00:00"),
            NaiveDate::from_ymd_opt(2026, 12, 3)
        );
        assert_eq!(parse_date("nope"), None);
    }
}
