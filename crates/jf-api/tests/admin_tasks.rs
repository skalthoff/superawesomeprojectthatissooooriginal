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
