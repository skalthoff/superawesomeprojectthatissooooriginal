//! Music browsing as Jellyfin Web and Jellify do it: albums, tracks,
//! artists, album artists, genres and direct audio streams.

use std::path::Path;
use std::process::Command;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::Config;
use jf_core::item::ItemKind;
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
        Self::with_lrclib(String::new()).await
    }

    async fn with_lrclib(lrclib_url: String) -> Self {
        Self::with_config(Config {
            lrclib_url,
            ..Config::default()
        })
        .await
    }

    /// No internet metadata lookups: scans don't wait on the network.
    async fn offline() -> Self {
        let mut config = Config::default();
        config.metadata.enabled = false;
        config.metadata.musicbrainz = false;
        Self::with_config(config).await
    }

    async fn with_config(config: Config) -> Self {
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
            cache_dir: cache.path().to_owned(),
            ..config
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

/// One second of tagged silence.
fn track(root: &Path, rel: &str, meta: &[(&str, &str)]) {
    track_secs(root, rel, meta, 1);
}

/// Tagged silence, `secs` long.
fn track_secs(root: &Path, rel: &str, meta: &[(&str, &str)], secs: u32) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=44100:cl=mono",
    ])
    .args(["-t", &secs.to_string()]);
    for (k, v) in meta {
        cmd.arg("-metadata").arg(format!("{k}={v}"));
    }
    assert!(cmd.arg(&p).status().unwrap().success());
}

fn names(v: &Value) -> Vec<String> {
    v["Items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["Name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn music_browse() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    for (n, title, artist) in [
        (1, "First Song", "Test Artist"),
        (2, "Second Song", "Guest"),
    ] {
        track(
            m,
            &format!("Test Artist/Test Album (2021)/0{n} - {title}.flac"),
            &[
                ("title", title),
                ("artist", artist),
                ("album_artist", "Test Artist"),
                ("album", "Test Album"),
                ("track", &n.to_string()),
                ("date", "2021"),
                ("genre", "Indie"),
            ],
        );
    }
    std::fs::write(
        m.join("Test Artist/Test Album (2021)/01 - First Song.lrc"),
        "[00:00.50]Hello",
    )
    .unwrap();

    let h = Harness::new().await;
    let (st, v) = h
        .call(
            "POST",
            "/Library/VirtualFolders?collectionType=music&refreshLibrary=false&name=Music",
            Some(json!({"LibraryOptions": {"PathInfos": [{"Path": m.to_str().unwrap()}]}})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{v}");
    let folders = h.get("/Library/VirtualFolders").await;
    let lib = folders[0]["ItemId"].as_str().unwrap().to_owned();
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();

    // Albums, as the music library page lists them.
    let albums = h
        .get(&format!(
            "/Users/{}/Items?SortBy=SortName&SortOrder=Ascending&IncludeItemTypes=MusicAlbum&Recursive=true&Fields=PrimaryImageAspectRatio,SortName,ChildCount&ParentId={lib}",
            h.user
        ))
        .await;
    assert_eq!(names(&albums), ["Test Album"]);
    let album = &albums["Items"][0];
    assert_eq!(album["AlbumArtist"], "Test Artist");
    assert_eq!(album["ProductionYear"], 2021);
    assert_eq!(album["ChildCount"], 2);
    assert_eq!(album["Artists"], json!(["Test Artist", "Guest"]));
    let album_id = album["Id"].as_str().unwrap().to_owned();
    let artist_id = album["AlbumArtists"][0]["Id"].as_str().unwrap().to_owned();
    // The artist folder, with the id Jellyfin gives a folder.
    let folder = h.get(&format!("/Items?ParentId={lib}")).await;
    assert_eq!(names(&folder), ["Test Artist"]);
    assert_eq!(folder["Items"][0]["Id"], artist_id);

    // The album's tracks in order.
    let tracks = h
        .get(&format!(
            "/Items?ParentId={album_id}&SortBy=ParentIndexNumber,IndexNumber,SortName&Fields=MediaSources,Genres&IncludeItemTypes=Audio"
        ))
        .await;
    assert_eq!(names(&tracks), ["First Song", "Second Song"]);
    let first = &tracks["Items"][0];
    assert_eq!(first["Album"], "Test Album");
    assert_eq!(first["AlbumId"], album_id);
    assert_eq!(first["AlbumArtist"], "Test Artist");
    assert_eq!(first["ArtistItems"][0]["Id"], artist_id);
    assert_eq!(first["HasLyrics"], true);
    assert_eq!(tracks["Items"][1]["HasLyrics"], false);
    assert_eq!(first["MediaType"], "Audio");
    assert_eq!(first["MediaSources"][0]["Container"], "flac");
    assert!(first["MediaSources"][0].get("VideoType").is_none());
    let genre_id = first["GenreItems"][0]["Id"].as_str().unwrap().to_owned();
    assert_eq!(
        genre_id,
        jf_db::name_id(ItemKind::MusicGenre, "Indie").to_string()
    );
    let guest_id = tracks["Items"][1]["ArtistItems"][0]["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        guest_id,
        jf_db::name_id(ItemKind::MusicArtist, "Guest").to_string()
    );
    let first_id = first["Id"].as_str().unwrap().to_owned();

    // Latest in the music library: new tracks as their album.
    let latest = h
        .get(&format!(
            "/Items/Latest?ParentId={lib}&userId={}&Limit=16",
            h.user
        ))
        .await;
    assert_eq!(latest.as_array().unwrap().len(), 1, "{latest}");
    assert_eq!(latest[0]["Id"], album_id);

    // Artist pages: albums by album artist, tracks they appear on.
    let by_artist = h
        .get(&format!(
            "/Items?AlbumArtistIds={artist_id}&IncludeItemTypes=MusicAlbum&Recursive=true"
        ))
        .await;
    assert_eq!(names(&by_artist), ["Test Album"]);
    let guest = h
        .get(&format!(
            "/Items?ContributingArtistIds={guest_id}&IncludeItemTypes=Audio,MusicAlbum&Recursive=true"
        ))
        .await;
    assert_eq!(names(&guest), ["Second Song", "Test Album"]);
    // By name, as Finamp and Jellyfin Web's artist links ask.
    let by_name = h
        .get("/Items?Artists=GUEST|Nobody&IncludeItemTypes=Audio&Recursive=true")
        .await;
    assert_eq!(names(&by_name), ["Second Song"]);
    let none = h
        .get(&format!(
            "/Items?ContributingArtistIds={artist_id}&IncludeItemTypes=MusicAlbum&Recursive=true"
        ))
        .await;
    assert_eq!(
        none["TotalRecordCount"], 0,
        "album artist, not contributing"
    );
    let of_album = h
        .get(&format!(
            "/Items?AlbumIds={album_id}&IncludeItemTypes=Audio&SortBy=Album,IndexNumber"
        ))
        .await;
    assert_eq!(of_album["TotalRecordCount"], 2);
    let by_genre = h
        .get(&format!(
            "/Items?GenreIds={genre_id}&IncludeItemTypes=MusicAlbum"
        ))
        .await;
    assert_eq!(names(&by_genre), ["Test Album"]);

    // Artist and genre lists.
    let artists = h
        .get(&format!("/Artists?ParentId={lib}&userId={}", h.user))
        .await;
    assert_eq!(names(&artists), ["Guest", "Test Artist"]);
    let album_artists = h
        .get(&format!(
            "/Artists/AlbumArtists?ParentId={lib}&Fields=SortName"
        ))
        .await;
    assert_eq!(names(&album_artists), ["Test Artist"]);
    assert_eq!(album_artists["Items"][0]["Type"], "MusicArtist");
    let lyrebird = h
        .get(&format!(
            "/Genres?userId={}&IncludeItemTypes=Audio,MusicAlbum,MusicArtist",
            h.user
        ))
        .await;
    assert_eq!(names(&lyrebird), ["Indie"]);
    assert_eq!(lyrebird["Items"][0]["Type"], "MusicGenre");
    // Within one album, the album's own genres (not the library's).
    let in_album = h
        .get(&format!(
            "/Genres?ParentId={album_id}&IncludeItemTypes=Audio"
        ))
        .await;
    assert_eq!(names(&in_album), ["Indie"]);
    let genres = h.get(&format!("/MusicGenres?ParentId={lib}")).await;
    assert_eq!(names(&genres), ["Indie"]);
    assert_eq!(genres["Items"][0]["Id"], genre_id);
    let one = h.get("/Artists/Guest").await;
    assert_eq!(one["Id"], guest_id);
    let one = h.get("/Artists/Test%20Artist").await;
    assert_eq!(one["Id"], artist_id);
    let one = h.get(&format!("/Items/{guest_id}")).await;
    assert_eq!(one["Type"], "MusicArtist");
    let search = h
        .get("/Items?searchTerm=gue&IncludeItemTypes=Audio,MusicAlbum,MusicArtist,Playlist&Recursive=true")
        .await;
    assert_eq!(names(&search), ["Guest"]);

    // Favourite artists, as Jellify's library tab asks.
    let (st, _) = h
        .call(
            "POST",
            &format!("/UserFavoriteItems/{guest_id}?userId={}", h.user),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let favs = h
        .get(&format!("/Artists?IsFavorite=true&userId={}", h.user))
        .await;
    assert_eq!(names(&favs), ["Guest"]);

    // Direct play.
    let info = h
        .get(&format!("/Items/{first_id}/PlaybackInfo?userId={}", h.user))
        .await;
    let url = info["MediaSources"][0]["DirectStreamUrl"].as_str().unwrap();
    assert!(
        url.starts_with(&format!("/Audio/{first_id}/stream.flac")),
        "{url}"
    );
    let req = Request::builder()
        .uri(format!("/Audio/{first_id}/stream?static=true"))
        .header(
            header::AUTHORIZATION,
            format!(r#"{CLIENT}, Token="{}""#, h.token),
        )
        .header(header::RANGE, "bytes=0-3")
        .body(Body::empty())
        .unwrap();
    let resp = h.svc.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(resp.headers()[header::CONTENT_TYPE], "audio/flac");
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&body[..], b"fLaC");
}

#[tokio::test]
async fn playlists() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    for (n, title) in [(1, "Alpha"), (2, "Bravo"), (3, "Charlie")] {
        track(
            m,
            &format!("Band/Record/0{n} {title}.flac"),
            &[
                ("title", title),
                ("artist", "Band"),
                ("album", "Record"),
                ("track", &n.to_string()),
            ],
        );
    }
    let h = Harness::new().await;
    let lib = h
        .state
        .db
        .create_library(
            "Music",
            Some("music"),
            &[m.to_str().unwrap().to_owned()],
            &json!({}),
        )
        .await
        .unwrap();
    h.state.refresher.refresh_library(lib.id).await.unwrap();
    let tracks = h
        .get(&format!(
            "/Items?ParentId={}&IncludeItemTypes=Audio&Recursive=true&SortBy=IndexNumber",
            lib.id
        ))
        .await;
    let t: Vec<String> = tracks["Items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["Id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(t.len(), 3);

    // Create with two tracks, as Jellify does.
    let created = h
        .call(
            "POST",
            "/Playlists",
            Some(
                json!({"Name": "Mix", "Ids": [t[0], t[1]], "UserId": h.user, "MediaType": "Audio"}),
            ),
        )
        .await;
    assert_eq!(created.0, StatusCode::OK, "{}", created.1);
    let pl = created.1["Id"].as_str().unwrap().to_owned();
    let mine = h
        .get(&format!(
            "/Items?userId={}&includeItemTypes=Playlist&recursive=true&sortBy=SortName&fields=ChildCount",
            h.user
        ))
        .await;
    assert_eq!(names(&mine), ["Mix"]);
    assert_eq!(mine["Items"][0]["ChildCount"], 2);
    assert_eq!(mine["Items"][0]["MediaType"], "Audio");
    let views = h.get(&format!("/UserViews?userId={}", h.user)).await;
    assert!(
        views["Items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["CollectionType"] == "playlists"),
        "{views}"
    );

    let entries = |v: &Value| -> Vec<(String, String)> {
        v["Items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| {
                (
                    i["Name"].as_str().unwrap().to_owned(),
                    i["PlaylistItemId"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let items = h
        .get(&format!("/Playlists/{pl}/Items?userId={}", h.user))
        .await;
    let e = entries(&items);
    assert_eq!(e.len(), 2);
    // The first occurrence's entry id is the item's.
    assert_eq!(e[0].1, t[0]);

    // Adding a track already there does nothing, unless duplicates are
    // allowed (the fork's flag).
    let st = h
        .call(
            "POST",
            &format!("/Playlists/{pl}/Items?ids={},{}", t[0], t[2]),
            None,
        )
        .await
        .0;
    assert_eq!(st, StatusCode::NO_CONTENT);
    h.call(
        "POST",
        &format!("/Playlists/{pl}/Items?ids={}&allowDuplicates=true", t[0]),
        None,
    )
    .await;
    let e = entries(&h.get(&format!("/Playlists/{pl}/Items")).await);
    let order: Vec<&str> = e.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(order, ["Alpha", "Bravo", "Charlie", "Alpha"]);
    assert_ne!(e[3].1, e[0].1, "a repeat gets its own entry id");

    // Lyrebird lists a playlist's tracks through /Items.
    let via_items = h
        .get(&format!(
            "/Items?ParentId={pl}&UserId={}&IncludeItemTypes=Audio&Fields=PlaylistItemId",
            h.user
        ))
        .await;
    assert_eq!(entries(&via_items), e);
    assert_eq!(via_items["TotalRecordCount"], 4);

    // Move the last entry to the top, then remove it.
    let st = h
        .call(
            "POST",
            &format!("/Playlists/{pl}/Items/{}/Move/0", e[3].1),
            None,
        )
        .await
        .0;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let e = entries(&h.get(&format!("/Playlists/{pl}/Items")).await);
    assert_eq!(e[0].0, "Alpha");
    let repeat = e[0].1.clone();
    h.call(
        "DELETE",
        &format!("/Playlists/{pl}/Items?entryIds={repeat}"),
        None,
    )
    .await;
    let e = entries(&h.get(&format!("/Playlists/{pl}/Items")).await);
    let order: Vec<&str> = e.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(order, ["Alpha", "Bravo", "Charlie"]);

    // The fork's batch move, sort and shuffle.
    h.call(
        "POST",
        &format!("/Playlists/{pl}/Items/Move"),
        Some(json!({"Items": [{"PlaylistItemId": e[2].1, "NewIndex": 0}]})),
    )
    .await;
    let e = entries(&h.get(&format!("/Playlists/{pl}/Items")).await);
    assert_eq!(e[0].0, "Charlie");
    h.call(
        "POST",
        &format!("/Playlists/{pl}/Sort"),
        Some(json!({"SortBy": "Name", "SortOrder": "Descending"})),
    )
    .await;
    let e = entries(&h.get(&format!("/Playlists/{pl}/Items")).await);
    let order: Vec<&str> = e.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(order, ["Charlie", "Bravo", "Alpha"]);
    let st = h
        .call("POST", &format!("/Playlists/{pl}/Shuffle"), None)
        .await
        .0;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let e = entries(
        &h.get(&format!("/Playlists/{pl}/Items?StartIndex=1&Limit=1"))
            .await,
    );
    assert_eq!(e.len(), 1);

    // Rename, then sharing info.
    let st = h
        .call(
            "POST",
            &format!("/Playlists/{pl}"),
            Some(json!({"Name": "Renamed"})),
        )
        .await
        .0;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(h.get(&format!("/Items/{pl}")).await["Name"], "Renamed");
    let info = h.get(&format!("/Playlists/{pl}")).await;
    assert_eq!(info["OpenAccess"], false);
    assert_eq!(info["ItemIds"].as_array().unwrap().len(), 3);

    // Another user doesn't see it until it is shared.
    let other = h
        .state
        .db
        .create_user("guest", None, &json!({}), &json!({}))
        .await
        .unwrap();
    let theirs = h
        .get(&format!(
            "/Items?userId={}&includeItemTypes=Playlist&recursive=true",
            other.id
        ))
        .await;
    assert_eq!(theirs["TotalRecordCount"], 0);
    h.call(
        "POST",
        &format!("/Playlists/{pl}/Users/{}", other.id),
        Some(json!({"CanEdit": false})),
    )
    .await;
    let theirs = h
        .get(&format!(
            "/Items?userId={}&includeItemTypes=Playlist&recursive=true",
            other.id
        ))
        .await;
    assert_eq!(names(&theirs), ["Renamed"]);
    let users = h.get(&format!("/Playlists/{pl}/Users")).await;
    assert_eq!(users[0]["CanEdit"], false);

    // An editor changes items but can't publish the playlist.
    h.call(
        "POST",
        &format!("/Playlists/{pl}/Users/{}", other.id),
        Some(json!({"CanEdit": true})),
    )
    .await;
    h.state
        .db
        .create_session(
            "guest-token",
            &NewSession {
                user_id: other.id,
                device_id: "dev-2",
                device_name: "Phone",
                client: "Jellify",
                app_version: "1",
            },
        )
        .await
        .unwrap();
    let as_guest = |method: &str, uri: String, body: Value| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header(
                header::AUTHORIZATION,
                format!(r#"{CLIENT}, Token="guest-token""#),
            )
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let resp = h
        .svc
        .clone()
        .oneshot(as_guest(
            "POST",
            format!("/Playlists/{pl}"),
            json!({"IsPublic": true}),
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = h
        .svc
        .clone()
        .oneshot(as_guest(
            "POST",
            format!("/Playlists/{pl}/Items?ids={}", t[0]),
            Value::Null,
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        h.get(&format!("/Playlists/{pl}")).await["OpenAccess"],
        false
    );

    // An empty playlist lists nothing.
    let empty = h
        .call(
            "POST",
            &format!("/Playlists?Name=Empty&UserId={}", h.user),
            None,
        )
        .await
        .1["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    let items = h.get(&format!("/Playlists/{empty}/Items")).await;
    assert_eq!(items["TotalRecordCount"], 0);

    // Delete.
    let st = h.call("DELETE", &format!("/Items/{pl}"), None).await.0;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = h.call("GET", &format!("/Playlists/{pl}/Items"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

/// A stand-in for LRCLIB: lyrics for "Band - Known", nothing else.
async fn fake_lrclib() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use axum::extract::Query;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    let record = json!({
        "id": 42, "trackName": "Known", "artistName": "Band", "albumName": "Record",
        "duration": 1.0, "instrumental": false,
        "plainLyrics": "Hello\nWorld", "syncedLyrics": "[00:00.10]Hello\n[00:00.60]World",
    });
    let (r1, r2, r3) = (record.clone(), record.clone(), record);
    let app = axum::Router::new()
        .route(
            "/api/get",
            axum::routing::get(move |Query(q): Query<HashMap<String, String>>| {
                let r = r1.clone();
                c.fetch_add(1, Ordering::SeqCst);
                async move {
                    if q.get("track_name").map(String::as_str) == Some("Known")
                        && q.get("artist_name").map(String::as_str) == Some("Band")
                    {
                        (StatusCode::OK, axum::Json(r))
                    } else {
                        (StatusCode::NOT_FOUND, axum::Json(json!({"code": 404})))
                    }
                }
            }),
        )
        .route(
            "/api/search",
            axum::routing::get(move || {
                let r = r2.clone();
                async move { axum::Json(json!([r])) }
            }),
        )
        .route(
            "/api/get/{id}",
            axum::routing::get(move || {
                let r = r3.clone();
                async move { axum::Json(r) }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), calls)
}

#[tokio::test]
async fn lyrics() {
    use std::sync::atomic::Ordering;
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    for (n, title) in [(1, "Local"), (2, "Known"), (3, "Unknown")] {
        track(
            m,
            &format!("Band/Record/0{n} {title}.flac"),
            &[
                ("title", title),
                ("artist", "Band"),
                ("album", "Record"),
                ("track", &n.to_string()),
            ],
        );
    }
    std::fs::write(
        m.join("Band/Record/01 Local.lrc"),
        "[ar:Band]\n[00:01.00]First line\n[00:02.50]Second line\n",
    )
    .unwrap();
    let (url, calls) = fake_lrclib().await;
    let h = Harness::with_lrclib(url).await;
    let lib = h
        .state
        .db
        .create_library(
            "Music",
            Some("music"),
            &[m.to_str().unwrap().to_owned()],
            &json!({}),
        )
        .await
        .unwrap();
    h.state.refresher.refresh_library(lib.id).await.unwrap();
    let tracks = h
        .get(&format!(
            "/Items?ParentId={}&IncludeItemTypes=Audio&Recursive=true&SortBy=IndexNumber",
            lib.id
        ))
        .await;
    let id = |n: usize| tracks["Items"][n]["Id"].as_str().unwrap().to_owned();
    assert_eq!(tracks["Items"][0]["HasLyrics"], true);
    assert_eq!(tracks["Items"][1]["HasLyrics"], false);

    // From the file next to the track; LRCLIB isn't asked.
    let l = h.get(&format!("/Audio/{}/Lyrics", id(0))).await;
    assert_eq!(l["Metadata"]["IsSynced"], true);
    assert_eq!(l["Metadata"]["Artist"], "Band");
    assert_eq!(l["Lyrics"][0]["Text"], "First line");
    assert_eq!(l["Lyrics"][1]["Start"], 25_000_000);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // From LRCLIB, then stored: a second view doesn't ask again, and the
    // track now says it has lyrics.
    let l = h.get(&format!("/Audio/{}/Lyrics", id(1))).await;
    assert_eq!(l["Lyrics"][1]["Text"], "World");
    assert_eq!(l["Lyrics"][1]["Start"], 6_000_000);
    h.get(&format!("/Audio/{}/Lyrics", id(1))).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let again = h.get(&format!("/Items/{}", id(1))).await;
    assert_eq!(again["HasLyrics"], true);

    // A miss is remembered too.
    let (st, _) = h
        .call("GET", &format!("/Audio/{}/Lyrics", id(2)), None)
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = h
        .call("GET", &format!("/Audio/{}/Lyrics", id(2)), None)
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Search and pick remote lyrics for the missing one.
    let found = h
        .get(&format!("/Audio/{}/RemoteSearch/Lyrics", id(2)))
        .await;
    assert_eq!(found[0]["Id"], "lrclib-42");
    assert_eq!(found[0]["ProviderName"], "LrcLib");
    assert_eq!(found[0]["Lyrics"]["Lyrics"][0]["Text"], "Hello");
    let preview = h.get("/Providers/Lyrics/lrclib-42").await;
    assert_eq!(preview["Metadata"]["IsSynced"], true);
    let (st, picked) = h
        .call(
            "POST",
            &format!("/Audio/{}/RemoteSearch/Lyrics/lrclib-42", id(2)),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{picked}");
    let l = h.get(&format!("/Audio/{}/Lyrics", id(2))).await;
    assert_eq!(l["Lyrics"][0]["Text"], "Hello");

    // Upload plain lyrics, then delete them.
    let (st, up) = h
        .call(
            "POST",
            &format!("/Audio/{}/Lyrics?fileName=a.txt", id(2)),
            Some(json!("ignored")),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{up}");
    let (st, _) = h
        .call("DELETE", &format!("/Audio/{}/Lyrics", id(2)), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
}

impl Harness {
    /// Run a scheduled task by its key and wait for it to end; returns its
    /// `LastExecutionResult`.
    async fn run_task(&self, key: &str) -> Value {
        let tasks = self.get("/ScheduledTasks").await;
        let id = tasks
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["Key"] == key)
            .unwrap_or_else(|| panic!("no task {key}"))["Id"]
            .as_str()
            .unwrap()
            .to_owned();
        let before =
            self.get(&format!("/ScheduledTasks/{id}")).await["LastExecutionResult"]["EndTimeUtc"]
                .clone();
        let (st, _) = self
            .call("POST", &format!("/ScheduledTasks/Running/{id}"), None)
            .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
        for _ in 0..300 {
            let t = self.get(&format!("/ScheduledTasks/{id}")).await;
            // A run that ended after this one was asked for.
            if t["State"] == "Idle"
                && t["LastExecutionResult"].is_object()
                && t["LastExecutionResult"]["EndTimeUtc"] != before
            {
                return t["LastExecutionResult"].clone();
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("task {key} did not finish");
    }
}

/// Two seconds of a tone at `volume`.
fn tone(root: &Path, rel: &str, volume: f64, meta: &[(&str, &str)]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=2",
    ])
    .arg("-af")
    .arg(format!("volume={volume}"));
    for (k, v) in meta {
        cmd.arg("-metadata").arg(format!("{k}={v}"));
    }
    assert!(cmd.arg(&p).status().unwrap().success());
}

#[tokio::test]
async fn audio_normalization_task() {
    let media = tempfile::tempdir().unwrap();
    let (on, off) = (media.path().join("on"), media.path().join("off"));
    for (n, vol) in [(1, 1.0), (2, 0.25)] {
        tone(
            &on,
            &format!("Band/Loud/0{n} T{n}.flac"),
            vol,
            &[
                ("title", &format!("T{n}")),
                ("artist", "Band"),
                ("album", "Loud"),
                ("track", &n.to_string()),
            ],
        );
    }
    tone(
        &off,
        "Other/Quiet/01 Q.flac",
        0.5,
        &[("title", "Q"), ("artist", "Other"), ("album", "Quiet")],
    );
    let h = Harness::new().await;
    let lib_on = h
        .state
        .db
        .create_library(
            "On",
            Some("music"),
            &[on.to_str().unwrap().to_owned()],
            &json!({"EnableLUFSScan": true}),
        )
        .await
        .unwrap();
    let lib_off = h
        .state
        .db
        .create_library(
            "Off",
            Some("music"),
            &[off.to_str().unwrap().to_owned()],
            &json!({}),
        )
        .await
        .unwrap();
    h.state.refresher.refresh_library(lib_on.id).await.unwrap();
    h.state.refresher.refresh_library(lib_off.id).await.unwrap();

    let result = h.run_task("AudioNormalization").await;
    assert_eq!(result["Status"], "Completed", "{result}");

    let tracks = h
        .get(&format!(
            "/Items?ParentId={}&IncludeItemTypes=Audio&Recursive=true&SortBy=IndexNumber",
            lib_on.id
        ))
        .await;
    let gain = |n: usize| tracks["Items"][n]["NormalizationGain"].as_f64().unwrap();
    // A quarter of the amplitude is about 12 dB quieter, so 12 dB more gain.
    assert!(
        (gain(1) - gain(0) - 12.04).abs() < 0.5,
        "{} {}",
        gain(0),
        gain(1)
    );
    let albums = h
        .get(&format!(
            "/Items?ParentId={}&IncludeItemTypes=MusicAlbum&Recursive=true",
            lib_on.id
        ))
        .await;
    let album_gain = albums["Items"][0]["NormalizationGain"].as_f64().unwrap();
    assert!(album_gain > gain(0) && album_gain < gain(1), "{album_gain}");

    // The library without EnableLUFSScan is left alone.
    let other = h
        .get(&format!(
            "/Items?ParentId={}&IncludeItemTypes=Audio&Recursive=true",
            lib_off.id
        ))
        .await;
    assert!(
        other["Items"][0].get("NormalizationGain").is_none(),
        "{other}"
    );
}

#[tokio::test]
async fn missing_lyrics_task() {
    use std::sync::atomic::Ordering;
    let media = tempfile::tempdir().unwrap();
    let (yes, no) = (media.path().join("yes"), media.path().join("no"));
    for root in [&yes, &no] {
        track(
            root,
            "Band/Record/02 Known.flac",
            &[("title", "Known"), ("artist", "Band"), ("album", "Record")],
        );
    }
    let (url, calls) = fake_lrclib().await;
    let h = Harness::with_lrclib(url).await;
    let lib = h
        .state
        .db
        .create_library(
            "Yes",
            Some("music"),
            &[yes.to_str().unwrap().to_owned()],
            &json!({}),
        )
        .await
        .unwrap();
    let skipped = h
        .state
        .db
        .create_library(
            "No",
            Some("music"),
            &[no.to_str().unwrap().to_owned()],
            &json!({"DisabledLyricFetchers": ["LrcLib"]}),
        )
        .await
        .unwrap();
    h.state.refresher.refresh_library(lib.id).await.unwrap();
    h.state.refresher.refresh_library(skipped.id).await.unwrap();

    let result = h.run_task("DownloadLyrics").await;
    assert_eq!(result["Status"], "Completed", "{result}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let found = h
        .get(&format!(
            "/Items?ParentId={}&IncludeItemTypes=Audio&Recursive=true",
            lib.id
        ))
        .await;
    assert_eq!(found["Items"][0]["HasLyrics"], true);
    // Stored, so a second run asks nothing.
    h.run_task("DownloadLyrics").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// A small LRCLIB dump (LRCLIB's own tables) with lyrics for
/// "Band - Known" only, as `dir/lrclib-db-dump-...sqlite3`.
async fn fake_dump(dir: &Path) {
    use std::str::FromStr;
    let opts = sqlx::sqlite::SqliteConnectOptions::from_str("sqlite://")
        .unwrap()
        .filename(dir.join("lrclib-db-dump-20261119T035719Z.sqlite3"))
        .create_if_missing(true);
    let pool = sqlx::SqlitePool::connect_with(opts).await.unwrap();
    for sql in [
        "CREATE TABLE tracks (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_lower TEXT,
           artist_name TEXT, artist_name_lower TEXT, album_name TEXT, album_name_lower TEXT,
           duration FLOAT, last_lyrics_id INTEGER, created_at DATETIME, updated_at DATETIME)",
        "CREATE TABLE lyrics (id INTEGER PRIMARY KEY AUTOINCREMENT, plain_lyrics TEXT,
           synced_lyrics TEXT, track_id INTEGER, has_plain_lyrics BOOLEAN,
           has_synced_lyrics BOOLEAN, instrumental BOOLEAN, source TEXT,
           created_at DATETIME, updated_at DATETIME)",
        "INSERT INTO tracks VALUES (77, 'Known', 'known', 'Band', 'band', 'Record', 'record',
           NULL, 700, NULL, NULL)",
        "INSERT INTO lyrics VALUES (700, 'From the dump', '[00:00.10]From the dump', 77, 1, 1, 0,
           NULL, NULL, NULL)",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    pool.close().await;
}

#[tokio::test]
async fn lyrics_from_the_lrclib_dump() {
    use std::sync::atomic::Ordering;
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    for (n, title) in [(2, "Known"), (3, "Unknown"), (4, "Later")] {
        track(
            m,
            &format!("Band/Record/0{n} {title}.flac"),
            &[("title", title), ("artist", "Band"), ("album", "Record")],
        );
    }
    let dumps = tempfile::tempdir().unwrap();
    fake_dump(dumps.path()).await;
    let (url, calls) = fake_lrclib().await;
    let mut config = Config {
        lrclib_url: url,
        ..Config::default()
    };
    config.lrclib_dump.dir = Some(dumps.path().to_owned());
    config.lrclib_dump.auto_download = false;
    config.metadata.enabled = false;
    config.metadata.musicbrainz = false;
    let h = Harness::with_config(config).await;
    let lib = h
        .state
        .db
        .create_library(
            "Music",
            Some("music"),
            &[m.to_str().unwrap().to_owned()],
            &json!({}),
        )
        .await
        .unwrap();
    h.state.refresher.refresh_library(lib.id).await.unwrap();
    let tracks = h
        .get(&format!(
            "/Items?ParentId={}&IncludeItemTypes=Audio&Recursive=true&SortBy=SortName",
            lib.id
        ))
        .await;
    let id = |name: &str| {
        tracks["Items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["Name"] == name)
            .unwrap()["Id"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    // In the dump: the website isn't asked.
    let l = h.get(&format!("/Audio/{}/Lyrics", id("Known"))).await;
    assert_eq!(l["Lyrics"][0]["Text"], "From the dump");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let stored = h
        .state
        .db
        .stored_lyrics(id("Known").parse().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.source, "lrclib-dump");
    assert_eq!(stored.remote_id.as_deref(), Some("77"));

    // Not in the dump: the website is asked (and has nothing).
    let (st, _) = h
        .call("GET", &format!("/Audio/{}/Lyrics", id("Unknown")), None)
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Search lists the dump's match first, then the website's; picking it
    // works without the website.
    let found = h
        .get(&format!("/Audio/{}/RemoteSearch/Lyrics", id("Known")))
        .await;
    assert_eq!(found[0]["Id"], "lrclib-77", "{found}");
    assert_eq!(found[1]["Id"], "lrclib-42", "{found}");
    let preview = h.get("/Providers/Lyrics/lrclib-77").await;
    assert_eq!(preview["Lyrics"][0]["Text"], "From the dump");

    // The refresh task indexes the dump in place, then matches the rest of
    // the library: "Later" goes to the website once; "Unknown" missed
    // after the dump was in place, so it isn't asked about again.
    let result = h.run_task("RefreshLyricsDump").await;
    assert_eq!(result["Status"], "Completed", "{result}");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(h.state.lyrics_dump.get().await.unwrap().indexed().await);
    let l = h.get(&format!("/Audio/{}/Lyrics", id("Known"))).await;
    assert_eq!(l["Lyrics"][0]["Text"], "From the dump");
}

#[tokio::test]
async fn personal_mixes_task() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    let artists = [
        ("Boards of Canada", "Electronic"),
        ("Aphex Twin", "Electronic"),
        ("Autechre", "Electronic"),
        ("Four Tet", "Electronic"),
        ("Nick Drake", "Folk"),
        ("Joni Mitchell", "Folk"),
    ];
    for (artist, genre) in artists {
        for n in 1..=4 {
            let title = format!("{artist} song {n}");
            // Long enough not to count as an interlude.
            track_secs(
                m,
                &format!("{artist}/Album/0{n} - {title}.flac"),
                &[
                    ("title", &title),
                    ("artist", artist),
                    ("album_artist", artist),
                    ("album", &format!("{artist} album")),
                    ("track", &n.to_string()),
                    ("genre", genre),
                ],
                60,
            );
        }
    }
    let h = Harness::offline().await;
    let lib = h
        .state
        .db
        .create_library(
            "Music",
            Some("music"),
            &[m.to_str().unwrap().to_owned()],
            &json!({}),
        )
        .await
        .unwrap();
    h.state.refresher.refresh_library(lib.id).await.unwrap();
    let tracks = h
        .get(&format!(
            "/Items?ParentId={}&IncludeItemTypes=Audio&Recursive=true&Fields=Artists",
            lib.id
        ))
        .await;
    // The listener loves Boards of Canada, Aphex Twin and Nick Drake.
    for t in tracks["Items"].as_array().unwrap() {
        let artist = t["Artists"][0].as_str().unwrap();
        let name = t["Name"].as_str().unwrap();
        if ["Boards of Canada", "Aphex Twin", "Nick Drake"].contains(&artist)
            && !name.ends_with('4')
        {
            let (st, _) = h
                .call(
                    "POST",
                    &format!("/UserFavoriteItems/{}", t["Id"].as_str().unwrap()),
                    None,
                )
                .await;
            assert_eq!(st, StatusCode::OK);
        }
    }
    let playlists_uri = format!(
        "/Users/{}/Items?IncludeItemTypes=Playlist&Recursive=true&SortBy=SortName",
        h.user
    );

    // Off by default: the task does nothing.
    let result = h.run_task("RefreshPersonalMixes").await;
    assert_eq!(result["Status"], "Completed", "{result}");
    assert_eq!(names(&h.get(&playlists_uri).await), Vec::<String>::new());

    let (st, _) = h
        .call(
            "POST",
            "/System/Configuration",
            Some(json!({"EnablePersonalMixes": true})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let result = h.run_task("RefreshPersonalMixes").await;
    assert_eq!(result["Status"], "Completed", "{result}");
    let made = h.get(&playlists_uri).await;
    let made_names = names(&made);
    assert!(
        made_names.iter().any(|n| n.starts_with("My Mix 1 \u{b7} ")),
        "{made_names:?}"
    );
    assert!(
        made_names.contains(&"My Daily Discovery".to_owned()),
        "{made_names:?}"
    );
    // Discovery has only songs the listener hasn't favourited.
    let disco = made["Items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["Name"] == "My Daily Discovery")
        .unwrap()["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    let entries = h
        .get(&format!("/Playlists/{disco}/Items?UserId={}", h.user))
        .await;
    let entries = entries["Items"].as_array().unwrap();
    assert!(!entries.is_empty());
    for e in entries {
        assert_ne!(e["UserData"]["IsFavorite"], true, "{e}");
    }

    // A renamed mix keeps its name; a deleted one isn't made again.
    let mix1 = made["Items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["Name"].as_str().unwrap().starts_with("My Mix 1"))
        .unwrap()["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    h.state
        .db
        .update_playlist(mix1.parse().unwrap(), Some("Mine now"), None, None)
        .await
        .unwrap();
    let (st, _) = h.call("DELETE", &format!("/Items/{disco}"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let result = h.run_task("RefreshPersonalMixes").await;
    assert_eq!(result["Status"], "Completed", "{result}");
    let after = names(&h.get(&playlists_uri).await);
    assert!(after.contains(&"Mine now".to_owned()), "{after:?}");
    assert!(
        !after.contains(&"My Daily Discovery".to_owned()),
        "{after:?}"
    );
    assert_eq!(after.len(), made_names.len() - 1, "{after:?}");
    // The engine doesn't learn from its own playlists.
    assert!(h.state.db.rec_playlist_entries().await.unwrap().is_empty());
}

#[tokio::test]
async fn share_pages() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    for (n, title) in [(1, "Opening <Song>"), (2, "Closer")] {
        track(
            m,
            &format!("Band/Record (2020)/0{n} - {n}.flac"),
            &[
                ("title", title),
                ("artist", "Band"),
                ("album_artist", "Band"),
                ("album", "Record"),
                ("track", &n.to_string()),
                ("date", "2020"),
            ],
        );
    }
    let data = tempfile::tempdir().unwrap();
    let mut config = Config {
        data_dir: data.path().to_owned(),
        ..Config::default()
    };
    config.metadata.enabled = false;
    config.metadata.musicbrainz = false;
    config.streaming.share_url = Some("https://tunez.example.com".into());
    let h = Harness::with_config(config).await;
    let (st, v) = h
        .call(
            "POST",
            "/Library/VirtualFolders?collectionType=music&refreshLibrary=false&name=Music",
            Some(json!({"LibraryOptions": {"PathInfos": [{"Path": m.to_str().unwrap()}]}})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{v}");
    let lib = h.get("/Library/VirtualFolders").await[0]["ItemId"]
        .as_str()
        .unwrap()
        .to_owned();
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let albums = h
        .get("/Items?IncludeItemTypes=MusicAlbum&Recursive=true")
        .await;
    let album_id = albums["Items"][0]["Id"].as_str().unwrap().to_owned();

    // Folders can't be shared; albums can.
    let (st, _) = h
        .call("POST", "/streaming/shares", Some(json!({"ItemId": lib})))
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, made) = h
        .call(
            "POST",
            "/streaming/shares",
            Some(json!({"ItemId": album_id, "ExpiresInDays": 7})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{made}");
    let token = made["Token"].as_str().unwrap().to_owned();
    assert_eq!(
        made["Url"],
        format!("https://tunez.example.com/share/{token}")
    );
    // No services set up here, so no service links.
    assert_eq!(made["Links"], json!({}));

    // The public page: title, track list (escaped) and preview tags.
    let (st, body, ct) = h.raw("GET", &format!("/share/{token}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(ct.starts_with("text/html"));
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains("<h1>Record</h1>"), "{html}");
    assert!(html.contains("Opening &lt;Song&gt;"));
    assert!(html.contains(r#"<meta property="og:type" content="music.album">"#));
    assert!(html.contains(&format!(
        r#"content="https://tunez.example.com/share/{token}/cover""#
    )));
    assert!(html.contains("Album by Band · 2020"));
    let (st, css, _) = h.raw("GET", "/share/style.css", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(String::from_utf8(css).unwrap().contains(".service"));

    // An overriding template in <data_dir>/share wins.
    std::fs::create_dir_all(data.path().join("share")).unwrap();
    std::fs::write(
        data.path().join("share/share.html"),
        "<p>{{title}} by {{subtitle}} ({{kind}}) {{secret}}</p>",
    )
    .unwrap();
    let (_, body, _) = h.raw("GET", &format!("/share/{token}"), None).await;
    assert_eq!(
        String::from_utf8(body).unwrap(),
        "<p>Record by Band (Album) </p>"
    );

    // Someone else's private playlist can't be published, even by an
    // admin; their own can.
    let bo = h
        .state
        .db
        .create_user("bo", None, &json!({}), &json!({}))
        .await
        .unwrap();
    let private = jf_core::id::JfId::new_random();
    h.state
        .db
        .create_playlist_with_id(&jf_db::NewPlaylist {
            id: private,
            name: "Secret mix".into(),
            owner_user_id: Some(bo.id),
            media_type: Some("Audio".into()),
            is_public: false,
            shares: vec![],
            created_at: None,
        })
        .await
        .unwrap();
    let (st, _) = h
        .call(
            "POST",
            "/streaming/shares",
            Some(json!({"ItemId": private.to_n()})),
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, v) = h
        .call(
            "POST",
            &format!("/Playlists?Name=Mine&UserId={}&MediaType=Audio", h.user),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (st, made_pl) = h
        .call(
            "POST",
            "/streaming/shares",
            Some(json!({"ItemId": v["Id"]})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{made_pl}");

    // The owner's list counts views; removing it ends the page.
    let list = h.get("/streaming/shares").await;
    let record = list["Items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["Token"] == token.as_str())
        .unwrap();
    assert_eq!(record["Name"], "Record");
    assert_eq!(record["Views"], 2);
    let (st, _) = h
        .call("DELETE", &format!("/streaming/shares/{token}"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _, _) = h.raw("GET", &format!("/share/{token}"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = h.raw("GET", &format!("/share/{token}/cover"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}
