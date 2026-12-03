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
    .args(["-t", "1"]);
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
