//! The dashboard's Scheduled Tasks, Activity and Logs pages, as Jellyfin
//! Web uses them.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::Config;
use jf_db::{Db, NewSession};
use serde_json::{Value, json};
use tower::ServiceExt;

const CLIENT: &str =
    r#"MediaBrowser Client="Jellyfin Web", Device="Firefox", DeviceId="dev-1", Version="10.11.0""#;

struct Harness {
    state: AppState,
    svc: jf_api::Service,
    user: String,
    _dir: tempfile::TempDir,
}

impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().join("data"),
            cache_dir: dir.path().join("cache"),
            ..Config::default()
        };
        let db = Db::open(&config.database_path()).await.unwrap();
        let user = db
            .create_user("admin", None, &json!({"IsAdministrator": true}), &json!({}))
            .await
            .unwrap();
        db.create_session(
            "t0k3n",
            &NewSession {
                user_id: user.id,
                device_id: "dev-1",
                device_name: "Firefox",
                client: "Jellyfin Web",
                app_version: "10.11.0",
            },
        )
        .await
        .unwrap();
        let state = AppState::new(db, config).await.unwrap();
        Self {
            svc: service(app(state.clone())),
            state,
            user: user.id.to_string(),
            _dir: dir,
        }
    }

    async fn raw(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Vec<u8>, String) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!(r#"{CLIENT}, Token="t0k3n""#));
        let req = match body {
            Some(b) => req
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let resp = self.svc.clone().oneshot(req).await.unwrap();
        let status = resp.status();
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
        (status, bytes, ct)
    }

    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (st, bytes, _) = self.raw(method, uri, body).await;
        (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
}

async fn task<'a>(tasks: &'a Value, key: &str) -> &'a Value {
    tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["Key"] == key)
        .unwrap_or_else(|| panic!("{key} task"))
}

#[tokio::test]
async fn tasks_have_triggers_and_results() {
    let h = Harness::new().await;
    let (st, tasks) = h.call("GET", "/ScheduledTasks", None).await;
    assert_eq!(st, StatusCode::OK);
    for key in [
        "RefreshLibrary",
        "RefreshTrickplayImages",
        "DeleteTranscodeFiles",
        "DeleteCacheFiles",
        "CleanLogFiles",
        "OptimizeDatabaseTask",
        "CleanActivityLog",
        "CleanupUserDataTask",
    ] {
        let t = task(&tasks, key).await;
        assert_eq!(t["State"], "Idle", "{key}");
        assert!(t["Triggers"].is_array(), "{key}");
    }
    let (_, hidden) = h.call("GET", "/ScheduledTasks?IsHidden=true", None).await;
    assert_eq!(hidden, json!([]));
    let clean = task(&tasks, "CleanActivityLog").await;
    assert_eq!(clean["Triggers"][0]["Type"], "IntervalTrigger");
    let id = clean["Id"].as_str().unwrap().to_owned();

    // Change the triggers; they stick.
    let weekly = json!([{ "Type": "WeeklyTrigger", "DayOfWeek": "Sunday",
                          "TimeOfDayTicks": 18_000_000_000i64 }]);
    let (st, _) = h
        .call(
            "POST",
            &format!("/ScheduledTasks/{id}/Triggers"),
            Some(weekly.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, t) = h.call("GET", &format!("/ScheduledTasks/{id}"), None).await;
    assert_eq!(t["Triggers"], weekly);
    let (st, _) = h
        .call("POST", "/ScheduledTasks/nope/Triggers", Some(json!([])))
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Run it: it ends Completed, and remembers that across a reload.
    let (st, _) = h
        .call("POST", &format!("/ScheduledTasks/Running/{id}"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let mut t = Value::Null;
    for _ in 0..100 {
        t = h
            .call("GET", &format!("/ScheduledTasks/{id}"), None)
            .await
            .1;
        if t["LastExecutionResult"]["Status"].is_string() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(t["LastExecutionResult"]["Status"], "Completed", "{t}");
    assert_eq!(t["LastExecutionResult"]["Key"], "CleanActivityLog");
    // Saved just after the run is marked done.
    let mut again = Value::Null;
    for _ in 0..100 {
        let reloaded = jf_api::tasks::Tasks::load_tasks(&h.state.db).await;
        again = reloaded.info_by_id(&h.state, &id).await.unwrap();
        if again["LastExecutionResult"].is_object() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(again["LastExecutionResult"]["Status"], "Completed");
    assert_eq!(again["Triggers"], weekly);

    // Every other maintenance task runs cleanly on an empty server.
    for key in [
        "DeleteCacheFiles",
        "CleanLogFiles",
        "OptimizeDatabaseTask",
        "CleanupUserDataTask",
        "DeleteTranscodeFiles",
    ] {
        let id = task(&tasks, key).await["Id"].as_str().unwrap().to_owned();
        h.call("POST", &format!("/ScheduledTasks/Running/{id}"), None)
            .await;
        let mut t = Value::Null;
        for _ in 0..200 {
            t = h
                .call("GET", &format!("/ScheduledTasks/{id}"), None)
                .await
                .1;
            if t["LastExecutionResult"]["Status"].is_string() && t["State"] == "Idle" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(
            t["LastExecutionResult"]["Status"], "Completed",
            "{key}: {t}"
        );
    }
    let (st, _) = h
        .call("DELETE", &format!("/ScheduledTasks/Running/{id}"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn sign_ins_reach_the_activity_log() {
    let h = Harness::new().await;
    let login = |pw: &str| {
        Request::builder()
            .method("POST")
            .uri("/Users/AuthenticateByName")
            // Another device: signing in again on dev-1 would replace the
            // harness's own session.
            .header(
                header::AUTHORIZATION,
                r#"MediaBrowser Client="Jellyfin Web", Device="Phone", DeviceId="dev-2", Version="10.11.0""#,
            )
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"Username": "admin", "Pw": pw}).to_string()))
            .unwrap()
    };
    let r = h.svc.clone().oneshot(login("")).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = h.svc.clone().oneshot(login("wrong")).await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    let (st, log) = h
        .call(
            "GET",
            "/System/ActivityLog/Entries?startIndex=0&limit=7",
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(log["TotalRecordCount"], 2, "{log}");
    assert_eq!(log["Items"][0]["Type"], "AuthenticationFailed");
    assert_eq!(log["Items"][0]["Severity"], "Error");
    assert_eq!(log["Items"][1]["Name"], "admin successfully authenticated");
    assert_eq!(log["Items"][1]["UserId"], h.user);

    // The dashboard's "hasUserId=false" filter shows only system entries.
    let (_, sys) = h
        .call("GET", "/System/ActivityLog/Entries?hasUserId=false", None)
        .await;
    assert_eq!(sys["TotalRecordCount"], 1);
    let (_, by_type) = h
        .call(
            "GET",
            "/System/ActivityLog/Entries?type=AuthenticationSucceeded&sortBy=Name&sortOrder=Ascending",
            None,
        )
        .await;
    assert_eq!(by_type["TotalRecordCount"], 1);
}

#[tokio::test]
async fn log_files_are_listed_and_served() {
    let h = Harness::new().await;
    let dir = h.state.config.log_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("log_20261204.log"), "line one\n").unwrap();
    std::fs::write(dir.join("notes.bin"), "not a log").unwrap();
    let (st, list) = h.call("GET", "/System/Logs", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["Name"], "log_20261204.log");
    assert_eq!(list[0]["Size"], 9);

    let (st, body, ct) = h
        .raw("GET", "/System/Logs/Log?name=LOG_20261204.log", None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(ct.starts_with("text/plain"));
    assert_eq!(body, b"line one\n");
    for bad in ["../data/jellyfin-rs.db", "nope.log"] {
        let (st, _, _) = h
            .raw("GET", &format!("/System/Logs/Log?name={bad}"), None)
            .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{bad}");
    }

    // A client's uploaded log lands beside the server's.
    let req = Request::builder()
        .method("POST")
        .uri("/ClientLog/Document")
        .header(header::AUTHORIZATION, format!(r#"{CLIENT}, Token="t0k3n""#))
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from("client says hi"))
        .unwrap();
    let r = h.svc.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let v: Value =
        serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let name = v["FileName"].as_str().unwrap();
    assert!(name.starts_with("upload_Jellyfin-Web_10.11.0_"), "{name}");
    assert_eq!(
        std::fs::read_to_string(dir.join(name)).unwrap(),
        "client says hi"
    );
}

#[tokio::test]
async fn system_info_can_restart() {
    let h = Harness::new().await;
    let (_, info) = h.call("GET", "/System/Info", None).await;
    assert_eq!(info["CanSelfRestart"], true);
    assert_eq!(info["IsShuttingDown"], false);
}

impl Harness {
    /// Run a task by key and wait for its result.
    async fn run_key(&self, key: &str) -> Value {
        let (_, tasks) = self.call("GET", "/ScheduledTasks", None).await;
        let id = task(&tasks, key).await["Id"].as_str().unwrap().to_owned();
        let (st, _) = self
            .call("POST", &format!("/ScheduledTasks/Running/{id}"), None)
            .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        for _ in 0..600 {
            let (_, t) = self
                .call("GET", &format!("/ScheduledTasks/{id}"), None)
                .await;
            if t["State"] == "Idle" && t["LastExecutionResult"].is_object() {
                return t["LastExecutionResult"].clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("{key} did not finish");
    }
}

/// Twelve seconds of test pattern in MP4 with three chapters.
fn chaptered_mp4(path: &std::path::Path) {
    let meta = path.with_extension("txt");
    std::fs::write(
        &meta,
        ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=4000\ntitle=One\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=4000\nEND=8000\ntitle=Two\n\
         [CHAPTER]\nTIMEBASE=1/1000\nSTART=8000\nEND=12000\ntitle=Three\n",
    )
    .unwrap();
    let ok = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=12",
        ])
        .arg("-i")
        .arg(&meta)
        .args([
            "-map_metadata",
            "1",
            "-map_chapters",
            "1",
            "-c:v",
            "libx264",
            "-g",
            "50",
        ])
        .arg(path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    std::fs::remove_file(meta).unwrap();
}

#[tokio::test]
async fn chapter_images_keyframes_and_people() {
    let media = tempfile::tempdir().unwrap();
    let movies = media.path().join("Movies/Test Film (2020)");
    std::fs::create_dir_all(&movies).unwrap();
    let file = movies.join("Test Film (2020).mp4");
    chaptered_mp4(&file);
    let h = Harness::new().await;
    let lib = h
        .state
        .db
        .create_library(
            "Movies",
            Some("movies"),
            &[media.path().join("Movies").to_str().unwrap().to_owned()],
            &json!({ "EnableChapterImageExtraction": true }),
        )
        .await
        .unwrap();
    h.state.refresher.refresh_library(lib.id).await.unwrap();
    let (_, items) = h
        .call(
            "GET",
            &format!(
                "/Items?ParentId={}&Recursive=true&IncludeItemTypes=Movie",
                lib.id
            ),
            None,
        )
        .await;
    let id = items["Items"][0]["Id"].as_str().unwrap().to_owned();

    // Before the task: chapters without pictures.
    let (_, item) = h
        .call("GET", &format!("/Items/{id}?Fields=Chapters"), None)
        .await;
    assert_eq!(item["Chapters"].as_array().unwrap().len(), 3, "{item}");
    assert!(item["Chapters"][1].get("ImageTag").is_none());

    let r = h.run_key("RefreshChapterImages").await;
    assert_eq!(r["Status"], "Completed", "{r}");
    let (_, item) = h
        .call("GET", &format!("/Items/{id}?Fields=Chapters"), None)
        .await;
    for ch in item["Chapters"].as_array().unwrap() {
        assert!(ch["ImageTag"].is_string(), "{item}");
    }
    let (st, bytes, ct) = h
        .raw("GET", &format!("/Items/{id}/Images/Chapter/2"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ct, "image/jpeg");
    assert!(bytes.len() > 1000);
    let (_, list) = h.call("GET", &format!("/Items/{id}/Images"), None).await;
    let chapter_count = list
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["ImageType"] == "Chapter")
        .count();
    assert_eq!(chapter_count, 3, "{list}");
    // Not an item image: ImageTags leave chapters out.
    assert!(item["ImageTags"].get("Chapter").is_none());

    // MP4 has no index read on demand; the task stores the keyframes (one
    // every two seconds here).
    let r = h.run_key("KeyframeExtraction").await;
    assert_eq!(r["Status"], "Completed", "{r}");
    let meta = std::fs::metadata(&file).unwrap();
    let mtime = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let kf = h
        .state
        .db
        .stored_keyframes(
            file.to_str().unwrap(),
            i64::try_from(meta.len()).unwrap(),
            i64::try_from(mtime).unwrap(),
        )
        .await
        .unwrap()
        .expect("keyframes stored");
    assert_eq!(kf.len(), 6, "{kf:?}");

    let r = h.run_key("RefreshPeople").await;
    assert_eq!(r["Status"], "Completed", "{r}");
}

/// Heavy work waits while someone watches, says so on the dashboard, and
/// "run" still starts it at once.
#[tokio::test]
async fn heavy_tasks_queue_while_someone_watches() {
    let h = Harness::new().await;
    let (_, tasks) = h.call("GET", "/ScheduledTasks", None).await;
    let id = task(&tasks, "OptimizeDatabaseTask").await["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Wanted now: at startup, and the server started a minute ago.
    let (st, _) = h
        .call(
            "POST",
            &format!("/ScheduledTasks/{id}/Triggers"),
            Some(json!([{ "Type": "StartupTrigger" }])),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    h.state
        .tasks
        .set_started_for_tests(chrono::Utc::now() - chrono::Duration::minutes(1));

    // Someone starts a movie.
    let m = h._dir.path().join("movies");
    let dir = m.join("Arrival (2016)");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Arrival (2016).mkv"), b"x").unwrap();
    let (st, _) = h
        .call(
            "POST",
            &format!(
                "/Library/VirtualFolders?collectionType=movies&name=Movies&paths={}",
                m.to_string_lossy().replace('/', "%2F")
            ),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, folders) = h.call("GET", "/Library/VirtualFolders", None).await;
    let lib = folders[0]["ItemId"].as_str().unwrap().to_owned();
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let (_, all) = h
        .call(
            "GET",
            &format!(
                "/Items?userId={}&Recursive=true&IncludeItemTypes=Movie",
                h.user
            ),
            None,
        )
        .await;
    let movie = all["Items"][0]["Id"].as_str().unwrap().to_owned();
    let report = json!({"ItemId": movie, "PlaySessionId": "p1", "PositionTicks": 0});
    let (st, _) = h.call("POST", "/Sessions/Playing", Some(report)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let mut t = Value::Null;
    for _ in 0..100 {
        t = h
            .call("GET", &format!("/ScheduledTasks/{id}"), None)
            .await
            .1;
        if t["QueueReason"].is_string() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(t["QueueState"], "Queued", "{t}");
    assert_eq!(t["QueueReason"], "someone is playing something", "{t}");
    // Jellyfin Web shows only the name and Idle/Running.
    assert_eq!(t["Name"], "Optimize database (queued)");
    assert_eq!(t["State"], "Idle");

    // "Run" doesn't wait.
    let (st, _) = h
        .call("POST", &format!("/ScheduledTasks/Running/{id}"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    for _ in 0..100 {
        t = h
            .call("GET", &format!("/ScheduledTasks/{id}"), None)
            .await
            .1;
        if t["LastExecutionResult"]["Status"].is_string() && t["State"] == "Idle" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(t["LastExecutionResult"]["Status"], "Completed", "{t}");
    // Done after startup: no longer wanted.
    assert_eq!(t["QueueState"], "Idle", "{t}");
    assert_eq!(t["Name"], "Optimize database");
}
