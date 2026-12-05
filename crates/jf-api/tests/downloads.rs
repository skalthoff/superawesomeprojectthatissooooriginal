//! Phone downloads end to end: the Android app's `/Items/{id}/Download`
//! gets 503 + Retry-After while a small copy is encoded, then the copy;
//! Findroid's downloader (Android's download manager) gets it from
//! `/Videos/{id}/stream?static=true`; the iPhone app's transcoded
//! download gets it as it is made; everyone else gets the original.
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
            ("iphone", "Jellyfin iOS", "dev-iphone"),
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

/// A server with one six-second 1080p film; its id, the original bytes.
async fn with_film() -> Option<(H, String, Vec<u8>, tempfile::TempDir)> {
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        return None;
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
    Some((h, id, original, media))
}

#[tokio::test(flavor = "multi_thread")]
async fn phones_get_a_small_copy_after_a_wait() {
    let Some((h, id, original, _media)) = with_film().await else {
        return;
    };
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

#[tokio::test(flavor = "multi_thread")]
async fn iphone_downloads_get_the_copy_as_it_is_made() {
    let Some((h, id, _original, _media)) = with_film().await else {
        return;
    };
    // Jellyfin for iOS's download profile: its playback profile with the
    // HLS transcodes taken out.
    let ios = |hls: bool| {
        let mut transcoding = vec![json!({
            "Type": "Video", "Container": "mp4", "VideoCodec": "h264",
            "AudioCodec": "aac,mp3,ac3,eac3,flac,alac", "Protocol": "http",
            "Context": "Static"
        })];
        if hls {
            transcoding.push(json!({
                "Type": "Video", "Container": "ts", "VideoCodec": "h264",
                "AudioCodec": "aac,mp3", "Protocol": "hls", "Context": "Streaming"
            }));
        }
        json!({"DeviceProfile": {
            "Name": if hls { "iOS 13+ Native Profile" } else { "iOS 13+ Download Profile" },
            "DirectPlayProfiles": [{
                "Type": "Video", "Container": "mp4,m4v", "VideoCodec": "hevc,h264",
                "AudioCodec": "aac,mp3,ac3,eac3,flac,alac"
            }],
            "TranscodingProfiles": transcoding,
            "SubtitleProfiles": [{"Method": "Encode"}]
        }})
    };
    let info = |body: Value| {
        let svc = h.svc.clone();
        let id = id.clone();
        async move {
            let req = Request::builder()
                .method("POST")
                .uri(format!("/Items/{id}/PlaybackInfo"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    header::AUTHORIZATION,
                    r#"MediaBrowser Client="Jellyfin iOS", Device="iPhone", DeviceId="x-iphone", Version="1.8.0", Token="iphone""#,
                )
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = svc.oneshot(req).await.unwrap();
            let b = resp.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<Value>(&b).unwrap()["MediaSources"][0].clone()
        }
    };

    // Playing: HLS as usual.
    let src = info(ios(true)).await;
    let url = src["TranscodingUrl"].as_str().unwrap_or_default();
    assert!(!url.contains("copy.mp4"), "{src}");

    // Downloading: one MP4 file.
    let src = info(ios(false)).await;
    assert_eq!(src["SupportsDirectPlay"], false, "{src}");
    assert_eq!(src["TranscodingSubProtocol"], "http");
    assert_eq!(src["TranscodingContainer"], "mp4");
    let url = src["TranscodingUrl"].as_str().unwrap().to_owned();
    assert!(
        url.contains("/copy.mp4?") && url.contains("api_key=iphone"),
        "{url}"
    );

    // The app sends no headers, only the token in the URL; the copy
    // arrives as it is encoded.
    let first = h.get(&url, "iphone", None, None).await;
    assert_eq!(first.status, StatusCode::OK);
    assert!(
        first.disposition.contains("Clip (2020).mp4"),
        "{}",
        first.disposition
    );
    let p = probe(&first.body);
    assert!(p.contains("height=720"), "{p}");
    assert!(p.contains("codec_name=aac|channels=2"), "{p}");
    assert!(p.contains("mp4"), "{p}");
    assert!(first.body.windows(4).any(|w| w == b"moof"), "fragmented");

    // Again, now that it's made: the same file, from the cache.
    let again = h.get(&url, "iphone", None, None).await;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.body, first.body);
}
