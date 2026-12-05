//! The image editor, end to end: upload, delete and reorder images, and
//! the effects and by-name image URLs clients use.

use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine;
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
    token: String,
    user: String,
    _cache: tempfile::TempDir,
}

impl Harness {
    async fn new() -> Self {
        let db = Db::open_in_memory().await.unwrap();
        let user = db
            .create_user("admin", None, &json!({"IsAdministrator": true}), &json!({}))
            .await
            .unwrap();
        let token = "t0k3n".to_owned();
        db.create_session(
            &token,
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
        let cache = tempfile::tempdir().unwrap();
        let config = Config {
            cache_dir: cache.path().join("cache"),
            data_dir: cache.path().join("data"),
            ..Config::default()
        };
        let state = AppState::new(db, config).await.unwrap();
        Self {
            svc: service(app(state.clone())),
            state,
            token,
            user: user.id.to_string(),
            _cache: cache,
        }
    }

    async fn raw(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Vec<u8>, String) {
        let req = Request::builder().method(method).uri(uri).header(
            header::AUTHORIZATION,
            format!(r#"{CLIENT}, Token="{}""#, self.token),
        );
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

    async fn send(&self, method: &str, uri: &str, ct: &str, body: Vec<u8>) -> StatusCode {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(
                header::AUTHORIZATION,
                format!(r#"{CLIENT}, Token="{}""#, self.token),
            )
            .header(header::CONTENT_TYPE, ct)
            .body(Body::from(body))
            .unwrap();
        self.svc.clone().oneshot(req).await.unwrap().status()
    }

    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (st, bytes, _) = self.raw(method, uri, body).await;
        (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn get(&self, uri: &str) -> Value {
        let (st, v) = self.call("GET", uri, None).await;
        assert_eq!(st, StatusCode::OK, "GET {uri}: {v}");
        v
    }
}

fn touch(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"x").unwrap();
}

/// A solid-colour PNG, base64-encoded as Jellyfin Web uploads it.
fn png_b64(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbImage::from_pixel(w, h, image::Rgb(rgb))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    base64::engine::general_purpose::STANDARD
        .encode(bytes)
        .into_bytes()
}

fn poster(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    image::RgbImage::from_pixel(400, 600, image::Rgb([200, 30, 30]))
        .save(p)
        .unwrap();
}

#[tokio::test]
async fn image_editor_uploads_deletes_and_reorders() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    poster(m, "movies/Alien (1979)/poster.jpg");
    let h = Harness::new().await;
    let movies_path = m.join("movies").to_string_lossy().into_owned();
    let (st, _) = h
        .call(
            "POST",
            "/Library/VirtualFolders?collectionType=movies&refreshLibrary=false&name=Movies",
            Some(json!({"LibraryOptions": {"PathInfos": [{"Path": movies_path}]}})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let lib = h.get("/Library/VirtualFolders").await[0]["ItemId"]
        .as_str()
        .unwrap()
        .to_owned();
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let movies = h.get("/Items?IncludeItemTypes=Movie&Recursive=true").await;
    let id = movies["Items"][0]["Id"].as_str().unwrap().to_owned();
    let infos = |v: &Value| -> Vec<(String, i64, i64)> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i["ImageType"].as_str().unwrap().to_owned(),
                    i["ImageIndex"].as_i64().unwrap(),
                    i["Width"].as_i64().unwrap_or(0),
                )
            })
            .collect()
    };

    // Two backdrops are added after each other; widths tell them apart.
    for w in [640, 800] {
        let st = h
            .send(
                "POST",
                &format!("/Items/{id}/Images/Backdrop"),
                "image/png",
                png_b64(w, 360, [10, 200, 10]),
            )
            .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    }
    // A new poster replaces the one next to the media.
    let st = h
        .send(
            "POST",
            &format!("/Items/{id}/Images/Primary"),
            "image/png",
            png_b64(300, 450, [0, 0, 255]),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let list = h.get(&format!("/Items/{id}/Images")).await;
    assert_eq!(
        infos(&list),
        [
            ("Backdrop".into(), 0, 640),
            ("Backdrop".into(), 1, 800),
            ("Primary".into(), 0, 300)
        ]
    );
    let (st, bytes, ct) = h
        .raw("GET", &format!("/Items/{id}/Images/Primary"), None)
        .await;
    assert_eq!((st, ct.as_str()), (StatusCode::OK, "image/png"));
    let px = image::load_from_memory(&bytes).unwrap().to_rgb8();
    assert_eq!(px.get_pixel(5, 5).0, [0, 0, 255]);

    // Wrong content type, or not an image.
    let st = h
        .send(
            "POST",
            &format!("/Items/{id}/Images/Primary"),
            "text/plain",
            png_b64(4, 4, [0, 0, 0]),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let st = h
        .send(
            "POST",
            &format!("/Items/{id}/Images/Primary"),
            "image/png",
            b"aGVsbG8=".to_vec(),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // A truncated PNG (right header, no image) is refused and the poster
    // stays.
    let st = h
        .send(
            "POST",
            &format!("/Items/{id}/Images/Primary"),
            "image/png",
            base64::engine::general_purpose::STANDARD
                .encode(b"\x89PNG\r\n\x1a\n")
                .into_bytes(),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let list = h.get(&format!("/Items/{id}/Images")).await;
    assert_eq!(infos(&list)[2], ("Primary".into(), 0, 300));

    // Swap the backdrops, then delete the first.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Items/{id}/Images/Backdrop/0/Index?newIndex=1"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let list = h.get(&format!("/Items/{id}/Images")).await;
    assert_eq!(infos(&list)[0], ("Backdrop".into(), 0, 800));
    let (st, _) = h
        .call(
            "POST",
            &format!("/Items/{id}/Images/Primary/0/Index?newIndex=1"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = h
        .call("DELETE", &format!("/Items/{id}/Images/Backdrop/0"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = h
        .call(
            "DELETE",
            &format!("/Items/{id}/Images/Primary?imageIndex=0"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let list = h.get(&format!("/Items/{id}/Images")).await;
    assert_eq!(infos(&list), [("Backdrop".into(), 0, 640)]);
    // The uploaded poster's file is gone too; the item's tags say so.
    let item = h.get(&format!("/Users/{}/Items/{id}", h.user)).await;
    assert!(item["ImageTags"].get("Primary").is_none(), "{item}");
    assert_eq!(item["BackdropImageTags"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn image_effects_and_by_name_urls() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    poster(m, "movies/Alien (1979)/poster.jpg");
    let h = Harness::new().await;
    let movies_path = m.join("movies").to_string_lossy().into_owned();
    h.call(
        "POST",
        "/Library/VirtualFolders?collectionType=movies&refreshLibrary=false&name=Movies",
        Some(json!({"LibraryOptions": {"PathInfos": [{"Path": movies_path}]}})),
    )
    .await;
    let lib = h.get("/Library/VirtualFolders").await[0]["ItemId"]
        .as_str()
        .unwrap()
        .to_owned();
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let movies = h.get("/Items?IncludeItemTypes=Movie&Recursive=true").await;
    let id = movies["Items"][0]["Id"].as_str().unwrap().to_owned();

    // A played bar along the bottom, in Jellyfin blue up to 50%.
    let (st, bytes, ct) = h
        .raw(
            "GET",
            &format!("/Items/{id}/Images/Primary?maxWidth=200&percentPlayed=50"),
            None,
        )
        .await;
    assert_eq!((st, ct.as_str()), (StatusCode::OK, "image/jpeg"));
    let img = image::load_from_memory(&bytes).unwrap().to_rgb8();
    assert_eq!(img.dimensions(), (200, 300));
    let blue = img.get_pixel(20, 296).0;
    assert!(blue[2] > 180 && blue[0] < 40, "{blue:?}");
    let poster_px = img.get_pixel(20, 100).0;
    assert!(poster_px[0] > 170, "{poster_px:?}");

    // Darkened and re-encoded as PNG.
    let (st, bytes, ct) = h
        .raw(
            "GET",
            &format!("/Items/{id}/Images/Primary/0?maxWidth=40&foregroundLayer=0.5&format=Png"),
            None,
        )
        .await;
    assert_eq!((st, ct.as_str()), (StatusCode::OK, "image/png"));
    let px = image::load_from_memory(&bytes).unwrap().to_rgb8();
    let p = px.get_pixel(10, 10).0;
    assert!((90..=110).contains(&p[0]), "{p:?}");

    // The legacy path form carries the count in the path.
    let (st, _, _) = h
        .raw(
            "GET",
            &format!("/Items/{id}/Images/Primary/0/tag/Jpg/100/150/0/4"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);

    // A folder's content type lands in the server configuration, and
    // clearing it removes it.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Items/{id}/ContentType?contentType=homevideos"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let conf = h.get("/System/Configuration").await;
    assert_eq!(conf["ContentTypes"][0]["Value"], "homevideos");
    assert!(
        conf["ContentTypes"][0]["Name"]
            .as_str()
            .unwrap()
            .ends_with("Alien (1979)")
    );
    h.call("POST", &format!("/Items/{id}/ContentType"), None)
        .await;
    let conf = h.get("/System/Configuration").await;
    assert_eq!(conf["ContentTypes"], json!([]));

    // Identify and the image picker answer in Jellyfin's shapes even with
    // no metadata services configured.
    let (st, v) = h
        .call(
            "POST",
            "/Items/RemoteSearch/Movie",
            Some(json!({"SearchInfo": {"Name": "Alien", "Year": 1979, "ProviderIds": {"Tmdb": null}}, "ItemId": id})),
        )
        .await;
    assert_eq!((st, v), (StatusCode::OK, json!([])));
    let (st, _) = h
        .call("POST", "/Items/RemoteSearch/Game", Some(json!({})))
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let v = h
        .get(&format!(
            "/Items/{id}/RemoteImages?type=Primary&startIndex=0&limit=30"
        ))
        .await;
    assert_eq!(
        v,
        json!({"Images": [], "TotalRecordCount": 0, "Providers": []})
    );
    assert_eq!(
        h.get(&format!("/Items/{id}/RemoteImages/Providers")).await,
        json!([])
    );
    let (st, _) = h
        .call(
            "POST",
            &format!("/Items/RemoteSearch/Apply/{id}?replaceAllImages=false"),
            Some(json!({"Name": "Alien", "ProviderIds": {"Tmdb": "348"}})),
        )
        .await;
    // The ids are kept even with no service to look them up in.
    assert_eq!(st, StatusCode::NO_CONTENT);
    let item = h
        .get(&format!("/Users/{}/Items/{id}?Fields=ProviderIds", h.user))
        .await;
    assert_eq!(item["ProviderIds"]["Tmdb"], "348");
    let (st, _) = h
        .call(
            "POST",
            &format!("/Items/{id}/RemoteImages/Download?type=Primary"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // Refresh with images off is accepted.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Items/{id}/Refresh?metadataRefreshMode=FullRefresh&imageRefreshMode=None&replaceAllMetadata=true&replaceAllImages=false"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // By name: no studio images here (404, routed), and a person with no
    // photo is the same.
    for uri in [
        "/Studios/Fox/Images/Primary",
        "/Persons/Nobody/Images/Primary/0",
        "/Genres/Horror/Images/Primary",
        "/MusicGenres/Rock/Images/Primary",
        "/Artists/Nobody/Images/Primary/0",
    ] {
        let (st, _, _) = h.raw("GET", uri, None).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn kept_person_photos_are_served_and_tagged() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    let nfo = m.join("movies/Alien (1979)/movie.nfo");
    std::fs::write(
        &nfo,
        "<movie><title>Alien</title><actor><name>Sigourney Weaver</name><role>Ripley</role></actor></movie>",
    )
    .unwrap();
    // A photo kept for her (as the importer keeps Jellyfin's).
    poster(m, "photos/sigourney.jpg");
    let h = Harness::new().await;
    let pid = jf_db::name_id(jf_core::item::ItemKind::Person, "Sigourney Weaver");
    h.state
        .db
        .put_name_images(
            pid,
            "imported",
            &["Primary", "Thumb"].map(|t| jf_db::ImageRecord {
                image_type: t.into(),
                path: m
                    .join("photos/sigourney.jpg")
                    .to_string_lossy()
                    .into_owned(),
                width: Some(400),
                height: Some(600),
                blurhash: None,
                modified_at: "2024-01-01T00:00:00Z".into(),
            }),
        )
        .await
        .unwrap();
    let movies_path = m.join("movies").to_string_lossy().into_owned();
    h.call(
        "POST",
        "/Library/VirtualFolders?collectionType=movies&refreshLibrary=false&name=Movies",
        Some(json!({"LibraryOptions": {"PathInfos": [{"Path": movies_path}]}})),
    )
    .await;
    let lib = h.get("/Library/VirtualFolders").await[0]["ItemId"]
        .as_str()
        .unwrap()
        .to_owned();
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let movies = h
        .get("/Items?IncludeItemTypes=Movie&Recursive=true&Fields=People")
        .await;
    let person = &movies["Items"][0]["People"][0];
    assert_eq!(person["Name"], "Sigourney Weaver");
    assert!(person["PrimaryImageTag"].is_string(), "{person}");

    let (st, _, ct) = h
        .raw(
            "GET",
            &format!("/Items/{}/Images/Primary", pid.to_n()),
            None,
        )
        .await;
    assert_eq!((st, ct.as_str()), (StatusCode::OK, "image/jpeg"));
    let p = h.get("/Persons/Sigourney%20Weaver").await;
    assert!(p["ImageTags"]["Primary"].is_string(), "{p}");
    assert!(p["ImageTags"]["Thumb"].is_string(), "{p}");
    let (st, _, _) = h
        .raw("GET", "/Persons/Sigourney%20Weaver/Images/Thumb/0", None)
        .await;
    assert_eq!(st, StatusCode::OK, "every kept type is served");
}

#[tokio::test]
async fn library_tiles_get_a_picture_like_jellyfins() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    poster(m, "movies/Alien (1979)/poster.jpg");
    let h = Harness::new().await;
    let movies_path = m.join("movies").to_string_lossy().into_owned();
    let (st, _) = h
        .call(
            "POST",
            "/Library/VirtualFolders?collectionType=movies&refreshLibrary=false&name=Movies",
            Some(json!({"LibraryOptions": {"PathInfos": [{"Path": movies_path}]}})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let lib = h.get("/Library/VirtualFolders").await[0]["ItemId"]
        .as_str()
        .unwrap()
        .to_owned();
    let view_tag = || async {
        let views = h.get(&format!("/UserViews?userId={}", h.user)).await;
        views["Items"][0]["ImageTags"]["Primary"]
            .as_str()
            .map(str::to_owned)
    };
    // An empty library has nothing to make one from.
    assert_eq!(view_tag().await, None);
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    // Made in the background once the refresh finishes.
    let mut made = None;
    for _ in 0..100 {
        made = view_tag().await;
        if made.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let made = made.expect("library picture made after the scan");
    let views = h.get(&format!("/UserViews?userId={}", h.user)).await;
    assert!(
        views["Items"][0]["PrimaryImageAspectRatio"]
            .as_f64()
            .unwrap()
            > 1.7
    );
    let (st, bytes, ct) = h
        .raw("GET", &format!("/Items/{lib}/Images/Primary"), None)
        .await;
    assert_eq!((st, ct.as_str()), (StatusCode::OK, "image/png"));
    let img = image::load_from_memory(&bytes).unwrap().to_rgb8();
    assert_eq!(img.dimensions(), (960, 540));
    // The poster, darkened, at the top; the name in white in the middle.
    let top = img.get_pixel(5, 5).0;
    assert!(top[0] > 80 && top[0] < 140 && top[1] < 30, "{top:?}");
    assert!((0..960).any(|x| img.get_pixel(x, 270).0 == [255, 255, 255]));

    // A picture a person uploads wins, and stays.
    let st = h
        .send(
            "POST",
            &format!("/Items/{lib}/Images/Primary"),
            "image/png",
            png_b64(640, 360, [0, 0, 255]),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let list = h.get(&format!("/Items/{lib}/Images")).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["Width"], 640);

    // Removing it brings a made one back.
    let (st, _) = h
        .call("DELETE", &format!("/Items/{lib}/Images/Primary"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let list = h.get(&format!("/Items/{lib}/Images")).await;
    assert_eq!(list[0]["Width"], 960, "{list}");

    // Renaming the library makes it again, with the new name.
    let (st, _) = h
        .call(
            "POST",
            "/Library/VirtualFolders/Name?name=Movies&newName=Films",
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let renamed = view_tag().await.unwrap();
    assert_ne!(renamed, made);

    // The Playlists tile is shared, so a private playlist's art stays off
    // it; a public one's is used.
    let movie = h.get("/Items?IncludeItemTypes=Movie&Recursive=true").await["Items"][0]["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (st, pl) = h
        .call(
            "POST",
            "/Playlists",
            Some(json!({"Name": "Mine", "Ids": [movie], "UserId": h.user, "IsPublic": false})),
        )
        .await;
    assert!(st.is_success(), "{pl}");
    let pl = pl["Id"].as_str().unwrap().to_owned();
    let st = h
        .send(
            "POST",
            &format!("/Items/{pl}/Images/Primary"),
            "image/png",
            png_b64(300, 300, [0, 255, 0]),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let folder = jf_db::playlists_folder_id();
    let tile = || async {
        h.state
            .refresher
            .refresh_library(lib.parse().unwrap())
            .await
            .unwrap();
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            if !h.state.db.item_images(folder).await.unwrap().is_empty() {
                return true;
            }
        }
        false
    };
    assert!(!tile().await, "a private playlist's art is not used");
    let (st, _) = h
        .call(
            "POST",
            &format!("/Playlists/{pl}"),
            Some(json!({"IsPublic": true})),
        )
        .await;
    assert!(st.is_success());
    assert!(tile().await, "a public playlist's art is used");
}
