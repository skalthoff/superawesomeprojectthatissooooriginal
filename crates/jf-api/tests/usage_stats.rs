//! Playback Reporting: the plugin's reports over imported history and
//! plays recorded here, and the dashboard page.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::Config;
use jf_core::id::JfId;
use jf_db::{Db, NewSession};
use serde_json::{Value, json};
use tower::ServiceExt;

const CLIENT: &str =
    r#"MediaBrowser Client="Jellyfin Web", Device="Firefox", DeviceId="dev-1", Version="10.11.0""#;

async fn call(
    svc: &jf_api::Service,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String, Vec<u8>) {
    call_as(svc, "t0k3n", method, uri, body).await
}

async fn call_as(
    svc: &jf_api::Service,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, String, Vec<u8>) {
    let req = Request::builder().method(method).uri(uri).header(
        header::AUTHORIZATION,
        format!(r#"{CLIENT}, Token="{token}""#),
    );
    let req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let resp = svc.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (st, ct, bytes)
}

async fn get(svc: &jf_api::Service, uri: &str) -> Value {
    let (st, _, body) = call(svc, "GET", uri, None).await;
    assert_eq!(
        st,
        StatusCode::OK,
        "GET {uri}: {}",
        String::from_utf8_lossy(&body)
    );
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn reports_cover_imported_and_new_plays() {
    let media = tempfile::tempdir().unwrap();
    let movie = media.path().join("movies/Alien (1979)/Alien (1979).mkv");
    std::fs::create_dir_all(movie.parent().unwrap()).unwrap();
    std::fs::write(&movie, b"x").unwrap();

    let db = Db::open_in_memory().await.unwrap();
    let anna = db
        .create_user("anna", None, &json!({"IsAdministrator": true}), &json!({}))
        .await
        .unwrap();
    let bo = db
        .create_user("bo", None, &json!({}), &json!({}))
        .await
        .unwrap();
    db.create_session(
        "t0k3n",
        &NewSession {
            user_id: anna.id,
            device_id: "dev-1",
            device_name: "Firefox",
            client: "Jellyfin Web",
            app_version: "10.11.0",
        },
    )
    .await
    .unwrap();
    db.create_session(
        "b0",
        &NewSession {
            user_id: bo.id,
            device_id: "dev-2",
            device_name: "Apple TV",
            client: "Infuse",
            app_version: "8",
        },
    )
    .await
    .unwrap();

    // The plugin's history: bo watched two episodes on 1 December, one of
    // them across 21:00 UTC.
    let at = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc);
    for (when, name, secs) in [
        ("2026-12-01T21:30:00Z", "Show - s01e01 - One", 3600),
        ("2026-12-01T22:00:00Z", "Show - s01e02 - Two", 1200),
    ] {
        db.import_play_event(
            bo.id,
            JfId::new_random(),
            "stop",
            None,
            Some("Infuse"),
            Some(secs * 10_000_000),
            None,
            Some(&json!({"Source": "PlaybackReporting", "ItemName": name, "ItemType": "Episode", "PlaybackMethod": "DirectPlay", "DeviceName": "Apple TV"})),
            at(when),
        )
        .await
        .unwrap();
    }

    let cache = tempfile::tempdir().unwrap();
    let state = AppState::new(
        db,
        Config {
            cache_dir: cache.path().to_owned(),
            ..Config::default()
        },
    )
    .await
    .unwrap();
    let svc = service(app(state.clone()));

    // Anna plays the movie here.
    let movies_path = media.path().join("movies").to_string_lossy().into_owned();
    let (st, _, _) = call(
        &svc,
        "POST",
        "/Library/VirtualFolders?collectionType=movies&refreshLibrary=false&name=Movies",
        Some(json!({"LibraryOptions": {"PathInfos": [{"Path": movies_path}]}})),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let lib = get(&svc, "/Library/VirtualFolders").await[0]["ItemId"]
        .as_str()
        .unwrap()
        .to_owned();
    state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let items = get(&svc, "/Items?IncludeItemTypes=Movie&Recursive=true").await;
    let alien = items["Items"][0]["Id"].as_str().unwrap().to_owned();
    for (path, body) in [
        (
            "/Sessions/Playing",
            json!({"ItemId": alien, "PlaySessionId": "ps1", "PlayMethod": "Transcode"}),
        ),
        (
            "/Sessions/Playing/Stopped",
            json!({"ItemId": alien, "PlaySessionId": "ps1", "PositionTicks": 50_000_000}),
        ),
    ] {
        let (st, _, _) = call(&svc, "POST", path, Some(body)).await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    }
    let today = Utc::now().date_naive().format("%Y-%m-%d").to_string();

    // Everyone, across the whole history.
    let window = format!("days=3650&endDate={today}&timezoneOffset=0");
    let users = get(&svc, &format!("/user_usage_stats/user_activity?{window}")).await;
    assert_eq!(users.as_array().unwrap().len(), 2);
    assert_eq!(users[0]["user_name"], "anna");
    assert_eq!(users[0]["item_name"], "Alien");
    assert_eq!(users[0]["client_name"], "Jellyfin Web");
    assert_eq!(users[0]["device_name"], "Firefox");
    assert_eq!(users[1]["user_name"], "bo");
    assert_eq!(users[1]["total_count"], 2);
    assert_eq!(users[1]["total_time"], 4800);
    assert_eq!(users[1]["total_play_time"], "1 hour 20 minutes ");

    let types = get(&svc, "/user_usage_stats/type_filter_list").await;
    assert_eq!(types, json!(["Episode", "Movie"]));

    let methods = get(
        &svc,
        &format!("/user_usage_stats/PlaybackMethod/BreakdownReport?{window}"),
    )
    .await;
    assert!(
        methods
            .as_array()
            .unwrap()
            .contains(&json!({"label": "Transcode", "count": 1, "time": 0}))
    );
    let by_user = get(
        &svc,
        &format!("/user_usage_stats/UserId/BreakdownReport?{window}"),
    )
    .await;
    assert!(
        by_user
            .as_array()
            .unwrap()
            .contains(&json!({"label": "bo", "count": 2, "time": 4800}))
    );
    let (st, _, _) = call(
        &svc,
        "GET",
        &format!("/user_usage_stats/Nope/BreakdownReport?{window}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let shows = get(
        &svc,
        &format!("/user_usage_stats/GetTvShowsReport?{window}"),
    )
    .await;
    assert_eq!(shows, json!([{"label": "Show", "count": 2, "time": 4800}]));
    let movies = get(&svc, &format!("/user_usage_stats/MoviesReport?{window}")).await;
    assert_eq!(movies[0]["label"], "Alien");

    // 1 December, seen from UTC+1.
    let dec = "days=1&endDate=2026-12-01&timezoneOffset=1";
    let daily = get(
        &svc,
        &format!("/user_usage_stats/PlayActivity?{dec}&dataType=time"),
    )
    .await;
    let bo_row = daily
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["user_name"] == "bo")
        .unwrap();
    assert_eq!(bo_row["user_usage"], json!({"2026-12-01": 4800}));
    assert_eq!(
        daily.as_array().unwrap().last().unwrap()["user_id"],
        "labels_user"
    );
    // The plugin logged when plays began: episode 1 ran 21:30 to 22:30
    // UTC (22:30 to 23:30 local), episode 2 from 22:00 UTC (23:00 local).
    let hourly = get(&svc, &format!("/user_usage_stats/HourlyReport?{dec}")).await;
    assert_eq!(hourly.as_object().unwrap().len(), 7 * 24);
    assert_eq!(hourly["2-22"], 1800);
    assert_eq!(hourly["2-23"], 1800 + 1200);
    // Filtered to movies, bo's episodes don't count anywhere.
    let movies_only = get(
        &svc,
        &format!("/user_usage_stats/user_activity?{window}&filter=Movie"),
    )
    .await;
    assert_eq!(movies_only.as_array().unwrap().len(), 1);
    assert_eq!(movies_only[0]["user_name"], "anna");
    let hist = get(
        &svc,
        &format!("/user_usage_stats/DurationHistogramReport?{dec}"),
    )
    .await;
    assert_eq!(hist["4"], 1);
    assert_eq!(hist["12"], 1);
    assert_eq!(hist["0"], 0);

    let day = get(
        &svc,
        &format!(
            "/user_usage_stats/{}/2026-12-01/GetItems?timezoneOffset=1",
            bo.id
        ),
    )
    .await;
    assert_eq!(day.as_array().unwrap().len(), 2);
    assert_eq!(day[0]["Name"], "Show - s01e01 - One");
    assert_eq!(day[0]["Time"], "10:30 PM");
    assert_eq!(day[0]["Duration"], "3600");
    // Filtered to movies, nothing.
    let none = get(
        &svc,
        &format!(
            "/user_usage_stats/{}/2026-12-01/GetItems?filter=Movie",
            bo.id
        ),
    )
    .await;
    assert_eq!(none, json!([]));

    // The dashboard lists the page and serves it with its script.
    let pages = get(&svc, "/web/ConfigurationPages?enableInMainMenu=true").await;
    assert_eq!(pages[0]["Name"], "playback_reporting");
    let (st, ct, body) = call(
        &svc,
        "GET",
        "/web/configurationpage?name=playback_reporting",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(ct.starts_with("text/html"));
    assert!(
        String::from_utf8(body)
            .unwrap()
            .contains("__plugin/playback_reporting.js")
    );
    let (st, ct, _) = call(
        &svc,
        "GET",
        "/web/ConfigurationPage?name=playback_reporting.js",
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(ct.starts_with("application/javascript"));

    // Only admins see the reports.
    let (st, _, _) = call_as(
        &svc,
        "b0",
        "GET",
        &format!("/user_usage_stats/user_activity?{window}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}
