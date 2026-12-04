//! Trickplay tiles and the Backups page, as Jellyfin Web asks for them.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::Config;
use jf_core::id::JfId;
use jf_db::{Db, NewSession, TrickplayInfo};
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

#[tokio::test]
async fn trickplay_tiles_and_playlist() {
    let media = tempfile::tempdir().unwrap();
    let file = media.path().join("movies/Alien (1979)/Alien (1979).mkv");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"x").unwrap();
    let h = Harness::new().await;
    let (st, _) = h
        .call(
            "POST",
            "/Library/VirtualFolders?collectionType=movies&refreshLibrary=false&name=Movies",
            Some(json!({"LibraryOptions": {"PathInfos": [{"Path": media.path().join("movies")}]}})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, folders) = h.call("GET", "/Library/VirtualFolders", None).await;
    let lib: JfId = folders[0]["ItemId"].as_str().unwrap().parse().unwrap();
    h.state.refresher.refresh_library(lib).await.unwrap();
    let (_, movies) = h
        .call(
            "GET",
            &format!(
                "/Users/{}/Items?IncludeItemTypes=Movie&Recursive=true",
                h.user
            ),
            None,
        )
        .await;
    let movie: JfId = movies["Items"][0]["Id"].as_str().unwrap().parse().unwrap();

    // Nothing yet: an empty map, and 404s.
    let (_, items) = h
        .call(
            "GET",
            &format!(
                "/Users/{}/Items?Ids={movie}&Fields=Chapters,Trickplay",
                h.user
            ),
            None,
        )
        .await;
    assert_eq!(items["Items"][0]["Trickplay"], json!({}));
    let (st, _) = h
        .call(
            "GET",
            &format!("/Videos/{movie}/Trickplay/320/tiles.m3u8"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // A set of 150 thumbnails: two tiles.
    let info_set = TrickplayInfo {
        width: 320,
        height: 180,
        tile_width: 10,
        tile_height: 10,
        thumbnail_count: 150,
        interval_ms: 10_000,
        bandwidth: 4000,
    };
    h.state.db.save_trickplay(movie, &[info_set]).await.unwrap();
    let root = h.state.config.trickplay_dir();
    for n in 0..2 {
        let p = jf_trickplay::tile_path(&root, movie, &info_set, n);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, format!("tile{n}")).unwrap();
    }

    let (_, items) = h
        .call(
            "GET",
            &format!(
                "/Users/{}/Items?Ids={movie}&Fields=Chapters,Trickplay",
                h.user
            ),
            None,
        )
        .await;
    let tp = &items["Items"][0]["Trickplay"][movie.to_n()]["320"];
    assert_eq!(
        tp,
        &json!({"Width": 320, "Height": 180, "TileWidth": 10, "TileHeight": 10,
                "ThumbnailCount": 150, "Interval": 10000, "Bandwidth": 4000})
    );
    // Single-item requests have every field.
    let (_, one) = h
        .call("GET", &format!("/Users/{}/Items/{movie}", h.user), None)
        .await;
    assert_eq!(one["Trickplay"][movie.to_n()]["320"]["ThumbnailCount"], 150);
    // Not asked for, not sent.
    let (_, plain) = h
        .call("GET", &format!("/Users/{}/Items?Ids={movie}", h.user), None)
        .await;
    assert!(plain["Items"][0].get("Trickplay").is_none());

    let (st, body, ct) = h
        .raw(
            "GET",
            &format!(
                "/Videos/{movie}/Trickplay/320/tiles.m3u8?MediaSourceId={}",
                movie.to_n()
            ),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ct, "application/x-mpegURL");
    let text = String::from_utf8(body).unwrap();
    assert!(text.contains("#EXT-X-IMAGES-ONLY"), "{text}");
    assert!(
        text.contains(&format!(
            "1.jpg?MediaSourceId={}&ApiKey=t0k3n",
            movie.to_n()
        )),
        "{text}"
    );
    assert!(text.contains("#EXTINF:500,"), "{text}");

    let (st, body, ct) = h
        .raw(
            "GET",
            &format!("/Videos/{movie}/Trickplay/320/1.jpg?ApiKey=t0k3n"),
            None,
        )
        .await;
    assert_eq!((st, ct.as_str()), (StatusCode::OK, "image/jpeg"));
    assert_eq!(body, b"tile1");
    for bad in ["2.jpg", "x.jpg", "1.png"] {
        let (st, _, _) = h
            .raw("GET", &format!("/Videos/{movie}/Trickplay/320/{bad}"), None)
            .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{bad}");
    }
    let (st, _, _) = h
        .raw("GET", &format!("/Videos/{movie}/Trickplay/640/0.jpg"), None)
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Library settings, as the library dialog shows them: the server's
    // switch where the library has none.
    let (_, folders) = h.call("GET", "/Library/VirtualFolders", None).await;
    let o = &folders[0]["LibraryOptions"];
    assert_eq!(o["EnableTrickplayImageExtraction"], true);
    assert_eq!(o["ExtractTrickplayImagesDuringLibraryScan"], true);
    assert_eq!(o["SaveTrickplayWithMedia"], false);

    // The movie, probed, is in the generator's queue until it has tiles...
    let db = &h.state.db;
    let facts = db.media_file_facts().await.unwrap();
    let info = jf_core::media::MediaInfo {
        run_time_ticks: Some(100 * 10_000_000),
        ..Default::default()
    };
    db.set_media_info_batch(&[(movie, info, facts[&movie].1.clone())])
        .await
        .unwrap();
    let all = jf_db::TrickplayScope {
        enabled: true,
        after_scan: false,
    };
    let queued = |scope| async move {
        db.trickplay_candidates(scope, 10 * 10_000_000, 10)
            .await
            .unwrap()
    };
    db.reset_trickplay_status().await.unwrap();
    assert_eq!(queued(all).await.len(), 1);
    assert!(!queued(all).await[0].changed);
    db.save_trickplay(movie, &[info_set]).await.unwrap();
    assert!(queued(all).await.is_empty());
    // ...and back in it, to be made again, after a refresh that asks.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Items/{movie}/Refresh?MetadataRefreshMode=None&RegenerateTrickplay=true"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let q = queued(all).await;
    assert_eq!(q.len(), 1);
    assert!(q[0].changed);
    // Not extracted during scans: only the daily and manual passes.
    let h = &h;
    let set_opts = move |v: Value| async move {
        let (st, _) = h
            .call(
                "POST",
                "/Library/VirtualFolders/LibraryOptions",
                Some(json!({"Id": lib, "LibraryOptions": v})),
            )
            .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    };
    set_opts(json!({"ExtractTrickplayImagesDuringLibraryScan": false})).await;
    let after_scan = jf_db::TrickplayScope {
        enabled: true,
        after_scan: true,
    };
    assert!(queued(after_scan).await.is_empty());
    assert_eq!(queued(all).await.len(), 1);
    // Off for the library: nothing, even with the server's switch on.
    set_opts(json!({"EnableTrickplayImageExtraction": false})).await;
    assert!(queued(all).await.is_empty());
    // On for the library with the server's switch off.
    set_opts(json!({"EnableTrickplayImageExtraction": true})).await;
    let server_off = jf_db::TrickplayScope {
        enabled: false,
        after_scan: false,
    };
    assert_eq!(queued(server_off).await.len(), 1);

    // Kept beside the media: the migrate task moves the tiles there, and
    // they are still served.
    db.update_library_options(lib, &json!({"SaveTrickplayWithMedia": true}))
        .await
        .unwrap();
    assert_eq!(h.state.trickplay.move_pass().await.unwrap(), 1);
    let beside = jf_trickplay::media_dir(file.to_str().unwrap()).join("320 - 10x10/1.jpg");
    assert_eq!(std::fs::read(&beside).unwrap(), b"tile1");
    assert!(!jf_trickplay::tile_path(&root, movie, &info_set, 1).exists());
    let (st, body, _) = h
        .raw("GET", &format!("/Videos/{movie}/Trickplay/320/1.jpg"), None)
        .await;
    assert_eq!((st, body.as_slice()), (StatusCode::OK, b"tile1".as_slice()));
    // And back.
    db.update_library_options(lib, &json!({})).await.unwrap();
    assert_eq!(h.state.trickplay.move_pass().await.unwrap(), 1);
    assert!(jf_trickplay::tile_path(&root, movie, &info_set, 1).exists());
    assert!(!beside.exists());

    // The dashboard lists the task.
    let (_, tasks) = h.call("GET", "/ScheduledTasks", None).await;
    let task = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["Key"] == "RefreshTrickplayImages")
        .expect("trickplay task");
    assert!(
        tasks
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["Key"] == "MoveTrickplayImages")
    );
    assert_eq!(task["State"], "Idle");
    let (st, _) = h
        .call(
            "GET",
            &format!("/ScheduledTasks/{}", task["Id"].as_str().unwrap()),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn backups_page() {
    let h = Harness::new().await;
    let (st, list) = h.call("GET", "/Backup", None).await;
    assert_eq!((st, list), (StatusCode::OK, json!([])));

    let (st, made) = h
        .call(
            "POST",
            "/Backup/Create",
            Some(json!({"Metadata": false, "Trickplay": false, "Subtitles": false, "Database": true})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{made}");
    let path = made["Path"].as_str().unwrap().to_owned();
    assert!(path.ends_with(".zip"), "{path}");
    assert_eq!(made["ServerVersion"], jf_core::COMPAT_API_VERSION);
    assert!(made["DateCreated"].as_str().is_some());

    let (_, list) = h.call("GET", "/Backup", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["Path"], path);

    let name = std::path::Path::new(&path)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let (st, m) = h
        .call("GET", &format!("/Backup/Manifest?path={name}"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(m["Options"]["Database"], true);
    let (st, _) = h.call("GET", "/Backup/Manifest?path=nope.zip", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // An empty body makes a database backup too.
    let (st, _, _) = h.raw("POST", "/Backup/Create", None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, _) = h
        .call(
            "POST",
            "/Backup/Restore",
            Some(json!({"ArchiveFileName": "../../nope.zip"})),
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}
