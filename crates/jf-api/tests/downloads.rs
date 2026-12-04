//! Phone downloads end to end: the Android app's `/Items/{id}/Download`
//! gets 503 + Retry-After while a small copy is encoded, then the copy;
//! Findroid's downloader (Android's download manager) gets it from
//! `/Videos/{id}/stream?static=true`; everyone else gets the original.
//! Needs ffmpeg (the CPU path, so the copy is H.264 + Opus here; on the
//! Arc it is AV1).

use std::process::Command;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::{Config, HwAccel, Transcoding};
use jf_db::{Db, NewSession};
use serde_json::{Value, json};
use tower::ServiceExt;

struct H {
    state: AppState,
    svc: jf_api::Service,
    _cache: tempfile::TempDir,
}

struct Resp {
    status: StatusCode,
    body: Vec<u8>,
    retry_after: Option<u64>,
    disposition: String,
}

impl H {
    async fn new() -> Self {
        let db = Db::open_in_memory().await.unwrap();
        let user = db
            .create_user("admin", None, &json!({"IsAdministrator": true}), &json!({}))
            .await
            .unwrap();
        for (tok, client, dev) in [
            ("android", "Jellyfin Android", "dev-android"),
            ("web", "Jellyfin Web", "dev-web"),
        ] {
            db.create_session(
                tok,
                &NewSession {
                    user_id: user.id,
                    device_id: dev,
                    device_name: "Phone",
                    client,
                    app_version: "2.6.3",
                },
            )
            .await
            .unwrap();
        }
        let cache = tempfile::tempdir().unwrap();
        let config = Config {
            cache_dir: cache.path().to_owned(),
            transcoding: Transcoding {
                hw_accel: HwAccel::None,
                ..Transcoding::default()
            },
            ..Config::default()
        };
        let state = AppState::new(db, config).await.unwrap();
        Self {
            svc: service(app(state.clone())),
            state,
            _cache: cache,
        }
    }

    /// `auth`: a full Authorization header for the token, or (None) the
    /// token in the URL only, as download managers send it.
    async fn get(&self, uri: &str, token: &str, client: Option<&str>, ua: Option<&str>) -> Resp {
        let mut req = Request::builder().uri(uri);
        if let Some(c) = client {
            req = req.header(
                header::AUTHORIZATION,
                format!(
                    r#"MediaBrowser Client="{c}", Device="Phone", DeviceId="x-{token}", Version="2.6.3", Token="{token}""#
                ),
            );
        }
        if let Some(ua) = ua {
            req = req.header(header::USER_AGENT, ua);
        }
        let resp = self
            .svc
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let retry_after = resp
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok());
        let disposition = resp
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let body = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        Resp {
            status,
            body,
            retry_after,
            disposition,
        }
    }
}

fn probe(bytes: &[u8]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("f");
    std::fs::write(&p, bytes).unwrap();
    let o = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name,height,channels:format=format_name",
            "-of",
            "compact",
        ])
        .arg(&p)
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn phones_get_a_small_copy_after_a_wait() {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        return;
    }
    let media = tempfile::tempdir().unwrap();
    let dir = media.path().join("movies/Clip (2020)");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Clip (2020).mkv");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1920x1080:rate=24",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=300:sample_rate=48000",
            "-t",
            "6",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-b:v",
            "12M",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "ac3",
            "-ac",
            "6",
        ])
        .arg(&file)
        .status()
        .unwrap();
    assert!(ok.success());
    let original = std::fs::read(&file).unwrap();

    let h = H::new().await;
    let path = media
        .path()
        .join("movies")
        .to_string_lossy()
        .replace('/', "%2F");
    let req = Request::builder()
        .method("POST")
        .uri(format!(
            "/Library/VirtualFolders?collectionType=movies&name=Movies&paths={path}"
        ))
        .header(
            header::AUTHORIZATION,
            r#"MediaBrowser Client="Jellyfin Web", Device="Phone", DeviceId="d", Version="1", Token="web""#,
        )
        .body(Body::empty())
        .unwrap();
    let resp = h.svc.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let r = h
        .get("/Library/VirtualFolders", "web", Some("Jellyfin Web"), None)
        .await;
    let lib: Value = serde_json::from_slice(&r.body).unwrap();
    let lib = lib[0]["ItemId"].as_str().unwrap().to_owned();
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let r = h
        .get(
            "/Items?Recursive=true&IncludeItemTypes=Movie",
            "web",
            Some("Jellyfin Web"),
            None,
        )
        .await;
    let items: Value = serde_json::from_slice(&r.body).unwrap();
    let id = items["Items"][0]["Id"].as_str().unwrap().to_owned();
    let download = format!("/Items/{id}/Download");

    // A browser gets the original file.
    let r = h.get(&download, "web", Some("Jellyfin Web"), None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body.len(), original.len());

    // The Android app: wait, with an estimate, then the copy.
    let r = h
        .get(&download, "android", Some("Jellyfin Android"), None)
        .await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    let wait = r.retry_after.expect("Retry-After");
    assert!((30..=3600).contains(&wait), "{wait}");
    let deadline = Instant::now() + Duration::from_secs(120);
    let copy = loop {
        let r = h
            .get(&download, "android", Some("Jellyfin Android"), None)
            .await;
        if r.status == StatusCode::OK {
            break r;
        }
        assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(Instant::now() < deadline, "copy never finished");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    assert!(
        copy.disposition.contains("Clip (2020).mkv"),
        "{}",
        copy.disposition
    );
    assert!(copy.body.len() < original.len() / 2);
    let p = probe(&copy.body);
    assert!(p.contains("height=720"), "{p}");
    assert!(p.contains("codec_name=opus|channels=2"), "{p}");
    assert!(p.contains("matroska"), "{p}");

    // Findroid hands the stream URL (token in the query) to Android's
    // download manager: the same copy. Its player gets the original.
    let stream = format!("/Videos/{id}/stream?static=true&ApiKey=android");
    let r = h
        .get(
            &stream,
            "android",
            None,
            Some("AndroidDownloadManager/14 (Linux; U; Android 14; Pixel 8 Build/AP2A)"),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body.len(), copy.body.len());
    let r = h.get(&stream, "android", None, Some("ExoPlayer")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body.len(), original.len());
}
