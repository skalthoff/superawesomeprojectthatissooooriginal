//! End-to-end: add libraries, scan, browse, play, resume, as Jellyfin Web
//! does it.

use std::path::Path;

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

fn touch(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"x").unwrap();
}

fn poster(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    image::RgbImage::from_pixel(400, 600, image::Rgb([200, 30, 30]))
        .save(p)
        .unwrap();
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
async fn libraries_browse_play_resume() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    poster(m, "movies/Alien (1979)/poster.jpg");
    touch(m, "movies/Heat (1995)/Heat (1995).mkv");
    touch(m, "tv/Show/Season 1/Show S01E01.mkv");
    touch(m, "tv/Show/Season 1/Show S01E02.mkv");
    touch(m, "tv/Show/Season 2/Show S02E01.mkv");
    poster(m, "tv/Show/poster.jpg");

    let h = Harness::new().await;
    let movies_path = m.join("movies").to_string_lossy().into_owned();
    let tv_path = m.join("tv").to_string_lossy().into_owned();

    // Add libraries the way the dashboard does.
    let (st, v) = h
        .call(
            "POST",
            "/Library/VirtualFolders?collectionType=movies&refreshLibrary=false&name=Movies",
            Some(json!({"LibraryOptions": {"PathInfos": [{"Path": movies_path}], "EnableRealtimeMonitor": true}})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{v}");
    let (st, _) = h
        .call(
            "POST",
            &format!(
                "/Library/VirtualFolders?collectionType=tvshows&name=Shows&paths={}",
                tv_path.replace('/', "%2F")
            ),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let folders = h.get("/Library/VirtualFolders").await;
    assert_eq!(folders.as_array().unwrap().len(), 2);
    let movies_lib = folders[0]["ItemId"].as_str().unwrap().to_owned();
    let tv_lib = folders[1]["ItemId"].as_str().unwrap().to_owned();
    assert_eq!(folders[0]["LibraryOptions"]["EnableRealtimeMonitor"], true);
    assert_eq!(folders[1]["Locations"][0], tv_path);

    for lib in [&movies_lib, &tv_lib] {
        h.state
            .refresher
            .refresh_library(lib.parse().unwrap())
            .await
            .unwrap();
    }

    // Home screen.
    let views = h.get(&format!("/UserViews?userId={}", h.user)).await;
    assert_eq!(names(&views), ["Movies", "Shows"]);
    assert_eq!(views["Items"][0]["CollectionType"], "movies");
    assert_eq!(views["Items"][1]["Type"], "CollectionFolder");

    // Movie library page, as Jellyfin Web asks for it.
    let movies = h
        .get(&format!(
            "/Users/{}/Items?SortBy=SortName,ProductionYear&SortOrder=Ascending&IncludeItemTypes=Movie&Recursive=true&Fields=PrimaryImageAspectRatio,MediaSourceCount&ImageTypeLimit=1&EnableImageTypes=Primary,Backdrop,Banner,Thumb&StartIndex=0&ParentId={movies_lib}&Limit=100",
            h.user
        ))
        .await;
    assert_eq!(names(&movies), ["Alien", "Heat"]);
    assert_eq!(movies["TotalRecordCount"], 2);
    // The alphabet picker counts what comes before a letter.
    let before_h = h
        .get(&format!(
            "/Items?ParentId={movies_lib}&IncludeItemTypes=Movie&Recursive=true&NameLessThan=H&Limit=0&EnableTotalRecordCount=true"
        ))
        .await;
    assert_eq!(before_h["TotalRecordCount"], 1);
    let from_h = h
        .get(&format!(
            "/Items?ParentId={movies_lib}&IncludeItemTypes=Movie&Recursive=true&NameStartsWithOrGreater=H"
        ))
        .await;
    assert_eq!(names(&from_h), ["Heat"]);
    let alien = &movies["Items"][0];
    assert_eq!(alien["ProductionYear"], 1979);
    let tag = alien["ImageTags"]["Primary"].as_str().unwrap().to_owned();
    assert_eq!(alien["UserData"]["Played"], false);
    let alien_id = alien["Id"].as_str().unwrap().to_owned();

    // The poster, resized for a card.
    let (st, bytes, ct) = h
        .raw(
            "GET",
            &format!(
                "/Items/{alien_id}/Images/Primary?fillHeight=300&fillWidth=200&quality=96&tag={tag}"
            ),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ct, "image/jpeg");
    let img = image::load_from_memory(&bytes).unwrap();
    assert_eq!((img.width(), img.height()), (200, 300));
    // Again, from the cache.
    let (st, bytes2, _) = h
        .raw(
            "GET",
            &format!("/Items/{alien_id}/Images/Primary?fillHeight=300&fillWidth=200&quality=96"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bytes, bytes2);
    let (st, _, _) = h
        .raw("GET", &format!("/Items/{alien_id}/Images/Backdrop/0"), None)
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Item page.
    let detail = h.get(&format!("/Users/{}/Items/{alien_id}", h.user)).await;
    assert_eq!(detail["Name"], "Alien");
    assert_eq!(detail["MediaSources"][0]["Protocol"], "File");
    assert_eq!(detail["LocalTrailerCount"], 0);

    // TV.
    let shows = h
        .get(&format!(
            "/Items?ParentId={tv_lib}&IncludeItemTypes=Series&Recursive=true&userId={}",
            h.user
        ))
        .await;
    assert_eq!(names(&shows), ["Show"]);
    let series_id = shows["Items"][0]["Id"].as_str().unwrap().to_owned();
    assert_eq!(shows["Items"][0]["UserData"]["UnplayedItemCount"], 3);
    assert_eq!(shows["Items"][0]["ChildCount"], 3);
    let seasons = h
        .get(&format!("/Shows/{series_id}/Seasons?userId={}", h.user))
        .await;
    assert_eq!(names(&seasons), ["Season 1", "Season 2"]);
    let s1 = seasons["Items"][0]["Id"].as_str().unwrap().to_owned();
    let eps = h
        .get(&format!(
            "/Shows/{series_id}/Episodes?seasonId={s1}&userId={}&Fields=Overview",
            h.user
        ))
        .await;
    assert_eq!(eps["TotalRecordCount"], 2);
    let e1 = eps["Items"][0]["Id"].as_str().unwrap().to_owned();
    let e2 = eps["Items"][1]["Id"].as_str().unwrap().to_owned();
    assert_eq!(eps["Items"][0]["SeriesName"], "Show");
    assert_eq!(eps["Items"][0]["SeasonName"], "Season 1");
    assert!(eps["Items"][0]["SeriesPrimaryImageTag"].is_string());

    // Recently added groups the new episodes under their series.
    let latest = h
        .get(&format!(
            "/Items/Latest?ParentId={tv_lib}&userId={}",
            h.user
        ))
        .await;
    assert_eq!(latest[0]["Type"], "Series");
    assert_eq!(latest[0]["ChildCount"], 3);

    // Watch episode 1: stopping with no known runtime counts as played.
    let (st, _) = h
        .call(
            "POST",
            "/Sessions/Playing",
            Some(json!({"ItemId": e1, "PositionTicks": 0})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    // A client that reports only some capabilities still lists the rest.
    let (st, _) = h
        .call(
            "POST",
            "/Sessions/Capabilities/Full",
            Some(json!({"PlayableMediaTypes": ["Video"], "SupportedCommands": []})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let live = h.get("/Sessions").await;
    assert_eq!(live[0]["NowPlayingItem"]["Id"], e1);
    assert_eq!(
        live[0]["Capabilities"]["PlayableMediaTypes"],
        json!(["Video"])
    );
    assert_eq!(
        live[0]["Capabilities"]["SupportsPersistentIdentifier"],
        true
    );
    let (st, _) = h
        .call(
            "POST",
            "/Sessions/Playing/Stopped",
            Some(json!({"ItemId": e1, "PositionTicks": 1_000_000})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let next = h
        .get(&format!("/Shows/NextUp?userId={}&Limit=24", h.user))
        .await;
    assert_eq!(next["Items"][0]["Id"], e2);
    let shows = h
        .get(&format!("/Items?Ids={series_id}&userId={}", h.user))
        .await;
    assert_eq!(shows["Items"][0]["UserData"]["UnplayedItemCount"], 2);

    // Half-way through a movie: it shows under "Continue watching".
    let (st, _) = h
        .call(
            "POST",
            "/Sessions/Playing/Progress",
            Some(json!({"ItemId": alien_id, "PositionTicks": 12_000_000_000_i64, "EventName": "timeupdate"})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let resume = h
        .get(&format!(
            "/UserItems/Resume?userId={}&MediaTypes=Video&Limit=12",
            h.user
        ))
        .await;
    assert_eq!(names(&resume), ["Alien"]);
    assert_eq!(
        resume["Items"][0]["UserData"]["PlaybackPositionTicks"],
        12_000_000_000_i64
    );

    // Favourites and played toggles.
    let (st, d) = h
        .call(
            "POST",
            &format!("/UserFavoriteItems/{alien_id}?userId={}", h.user),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(d["IsFavorite"], true);
    let favs = h
        .get(&format!(
            "/Items?Recursive=true&Filters=IsFavorite&IncludeItemTypes=Movie&userId={}",
            h.user
        ))
        .await;
    assert_eq!(names(&favs), ["Alien"]);
    let (st, d) = h
        .call("POST", &format!("/UserPlayedItems/{series_id}"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(d["Played"], true);
    assert_eq!(d["UnplayedItemCount"], 0);
    let (_, d) = h
        .call("DELETE", &format!("/UserPlayedItems/{e2}"), None)
        .await;
    assert_eq!(d["Played"], false);

    // Display preferences round-trip.
    let prefs = h
        .get(&format!(
            "/DisplayPreferences/usersettings?userId={}&client=emby",
            h.user
        ))
        .await;
    assert_eq!(prefs["SortBy"], "SortName");
    let mut p = prefs.clone();
    p["CustomPrefs"]["homesection0"] = json!("resume");
    let (st, _) = h
        .call(
            "POST",
            &format!(
                "/DisplayPreferences/usersettings?userId={}&client=emby",
                h.user
            ),
            Some(p),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let prefs = h
        .get(&format!(
            "/DisplayPreferences/usersettings?userId={}&client=emby",
            h.user
        ))
        .await;
    assert_eq!(prefs["CustomPrefs"]["homesection0"], "resume");

    // Search across libraries.
    let found = h
        .get("/Items?searchTerm=heat&Recursive=true&IncludeItemTypes=Movie")
        .await;
    assert_eq!(names(&found), ["Heat"]);

    // Rename and delete a library.
    let (st, _) = h
        .call(
            "POST",
            "/Library/VirtualFolders/Name?name=Shows&newName=TV",
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = h
        .call("DELETE", "/Library/VirtualFolders?name=TV", None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let views = h.get("/UserViews").await;
    assert_eq!(names(&views), ["Movies"]);
}

#[tokio::test]
async fn other_users_data_is_off_limits() {
    let h = Harness::new().await;
    let other = h
        .state
        .db
        .create_user("kid", None, &json!({}), &json!({}))
        .await
        .unwrap();
    h.state
        .db
        .create_session(
            "kidtoken",
            &NewSession {
                user_id: other.id,
                device_id: "dev-2",
                device_name: "TV",
                client: "Jellyfin Android TV",
                app_version: "1",
            },
        )
        .await
        .unwrap();
    let kid = Harness {
        token: "kidtoken".into(),
        user: other.id.to_string(),
        state: h.state.clone(),
        svc: h.svc.clone(),
        _cache: tempfile::tempdir().unwrap(),
    };
    let (st, _) = kid
        .call("GET", &format!("/Users/{}/Items", h.user), None)
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = kid.call("GET", "/Library/VirtualFolders", None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

fn have(cmd: &str) -> bool {
    std::process::Command::new(cmd)
        .arg("-version")
        .output()
        .is_ok()
}

#[tokio::test]
async fn playback_info_ranges_and_subtitles() {
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("ffmpeg not installed; skipping");
        return;
    }
    let media = tempfile::tempdir().unwrap();
    let dir = media.path().join("movies/Clip (2020)");
    std::fs::create_dir_all(&dir).unwrap();
    let srt = dir.join("in.srt.txt");
    std::fs::write(&srt, "1\n00:00:00,000 --> 00:00:01,000\nHello there\n").unwrap();
    let ok = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=320x240:rate=24",
        ])
        .args(["-f", "srt", "-i"])
        .arg(&srt)
        .args(["-map", "0", "-map", "1", "-c:v", "libx264", "-c:s", "srt"])
        .args(["-metadata:s:s:0", "language=eng"])
        .arg(dir.join("Clip (2020).mkv"))
        .status()
        .unwrap()
        .success();
    assert!(ok);
    std::fs::remove_file(&srt).unwrap();
    // An external subtitle too.
    std::fs::write(
        dir.join("Clip (2020).de.srt"),
        "1\n00:00:00,000 --> 00:00:01,000\nHallo\n",
    )
    .unwrap();

    let h = Harness::new().await;
    let lib = h
        .state
        .db
        .create_library(
            "Movies",
            Some("movies"),
            &[media.path().join("movies").to_string_lossy().into_owned()],
            &json!({}),
        )
        .await
        .unwrap();
    h.state.refresher.refresh_library(lib.id).await.unwrap();
    let movies = h.get("/Items?Recursive=true&IncludeItemTypes=Movie").await;
    let id = movies["Items"][0]["Id"].as_str().unwrap().to_owned();

    let (st, info) = h
        .call(
            "POST",
            &format!(
                "/Items/{id}/PlaybackInfo?UserId={}&StartTimeTicks=0",
                h.user
            ),
            Some(json!({"DeviceProfile": {}})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{info}");
    let src = &info["MediaSources"][0];
    assert_eq!(src["Container"], "mkv");
    assert!(src["RunTimeTicks"].as_i64().unwrap() > 15_000_000);
    let streams = src["MediaStreams"].as_array().unwrap();
    let subs: Vec<&Value> = streams.iter().filter(|s| s["Type"] == "Subtitle").collect();
    assert_eq!(subs.len(), 2, "{streams:?}");
    assert!(info["PlaySessionId"].is_string());

    // A byte range, as a browser seeking in the file asks for it.
    let req = Request::builder()
        .uri(format!(
            "/Videos/{id}/stream.mkv?Static=true&mediaSourceId={id}&api_key={}",
            h.token
        ))
        .header(header::RANGE, "bytes=0-99")
        .body(Body::empty())
        .unwrap();
    let resp = h.svc.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(resp.headers()[header::CONTENT_TYPE], "video/x-matroska");
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.len(), 100);
    // No token, no stream.
    let (st, _, _) = {
        let req = Request::builder()
            .uri(format!("/Videos/{id}/stream.mkv?Static=true"))
            .body(Body::empty())
            .unwrap();
        let resp = h.svc.clone().oneshot(req).await.unwrap();
        (resp.status(), (), ())
    };
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Embedded and external subtitles as WebVTT.
    for (sub, text) in [(subs[0], "Hello there"), (subs[1], "Hallo")] {
        let url = sub["DeliveryUrl"].as_str().unwrap();
        let (st, bytes, ct) = h.raw("GET", url, None).await;
        assert_eq!(st, StatusCode::OK, "{url}");
        assert!(ct.starts_with("text/vtt"));
        let body = String::from_utf8(bytes).unwrap();
        assert!(body.starts_with("WEBVTT") && body.contains(text), "{body}");
    }

    // Other formats, a window, and the HLS playlist.
    let embedded = subs[0]["Index"].as_i64().unwrap();
    let external = subs[1]["Index"].as_i64().unwrap();
    let base = format!("/Videos/{id}/{id}/Subtitles");
    let tok = &h.token;
    let (st, bytes, ct) = h
        .raw(
            "GET",
            &format!("{base}/{embedded}/Stream.srt?api_key={tok}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert!(ct.starts_with("application/x-subrip"));
    assert!(
        String::from_utf8(bytes)
            .unwrap()
            .contains("00:00:00,000 --> 00:00:01,000\nHello there")
    );
    let (_, bytes, _) = h
        .raw(
            "GET",
            &format!("{base}/{external}/0/Stream.js?api_key={tok}"),
            None,
        )
        .await;
    let j: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(j["TrackEvents"][0]["Text"], "Hallo");
    let (_, bytes, _) = h
        .raw(
            "GET",
            &format!("{base}/{external}/5000000/Stream.vtt?api_key={tok}"),
            None,
        )
        .await;
    // Started half a second in: the cue is clipped to the new zero.
    assert!(
        String::from_utf8(bytes)
            .unwrap()
            .contains("00:00:00.000 --> 00:00:00.500")
    );
    let (st, bytes, _) = h
        .raw(
            "GET",
            &format!("{base}/{embedded}/subtitles.m3u8?SegmentLength=1&api_key={tok}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let m3u8 = String::from_utf8(bytes).unwrap();
    let seg = m3u8.lines().find(|l| l.starts_with("stream.vtt")).unwrap();
    let (st, bytes, _) = h
        .raw("GET", &format!("{base}/{embedded}/{seg}"), None)
        .await;
    assert_eq!(st, StatusCode::OK, "{seg}");
    let first = String::from_utf8(bytes).unwrap();
    assert!(
        first.contains("X-TIMESTAMP-MAP=MPEGTS:900000") && first.contains("Hello there"),
        "{first}"
    );

    // A client that only takes SRT, embedded in mkv, gets it embedded.
    let (_, info) = h
        .call(
            "POST",
            &format!("/Items/{id}/PlaybackInfo?UserId={}", h.user),
            Some(json!({"DeviceProfile": {"SubtitleProfiles": [
                {"Format": "subrip", "Method": "Embed"},
                {"Format": "srt", "Method": "External"}
            ]}})),
        )
        .await;
    let subs: Vec<Value> = info["MediaSources"][0]["MediaStreams"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["Type"] == "Subtitle")
        .cloned()
        .collect();
    assert_eq!(subs[0]["DeliveryMethod"], "Embed");
    assert_eq!(subs[1]["DeliveryMethod"], "External");
    assert!(
        subs[1]["DeliveryUrl"]
            .as_str()
            .unwrap()
            .contains("/Stream.srt?")
    );

    // Upload a subtitle, see it listed, delete it.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Videos/{id}/Subtitles"),
            Some(json!({
                "Language": "fre", "Format": "srt", "IsForced": true,
                "IsHearingImpaired": false,
                // "1\n00:00:00,000 --> 00:00:01,000\nBonjour\n"
                "Data": "MQowMDowMDowMCwwMDAgLS0+IDAwOjAwOjAxLDAwMApCb25qb3VyCg=="
            })),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(dir.join("Clip (2020).fre.forced.srt").exists());
    let (_, info) = h
        .call(
            "POST",
            &format!("/Items/{id}/PlaybackInfo?UserId={}", h.user),
            None,
        )
        .await;
    let fre = info["MediaSources"][0]["MediaStreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["IsForced"] == true)
        .cloned()
        .unwrap();
    assert!(
        fre["DisplayTitle"].as_str().unwrap().starts_with("French"),
        "{fre}"
    );
    let (st, _) = h
        .call(
            "DELETE",
            &format!("/Videos/{id}/Subtitles/{}", fre["Index"]),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(!dir.join("Clip (2020).fre.forced.srt").exists());
    // OpenSubtitles without an API key says how to set it up.
    let (st, body) = h
        .call(
            "GET",
            &format!("/Items/{id}/RemoteSearch/Subtitles/eng"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    // Embedded tracks can't be deleted.
    let (st, _) = h
        .call(
            "DELETE",
            &format!("/Videos/{id}/Subtitles/{embedded}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn intros_and_credits_are_detected_and_served() {
    if !have("ffmpeg") || !have("ffprobe") {
        eprintln!("ffmpeg not installed; skipping");
        return;
    }
    let media = tempfile::tempdir().unwrap();
    let season = media.path().join("tv/Show/Season 01");
    std::fs::create_dir_all(&season).unwrap();
    let make = |n: u64, pre: u32| {
        let wav = jf_segments::test_audio::episode(media.path(), &format!("{n}.wav"), n, pre, 600);
        let ok = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=black:s=16x16:r=1",
            ])
            .arg("-i")
            .arg(&wav)
            .args(["-shortest", "-c:v", "mpeg4", "-c:a", "flac"])
            .arg(season.join(format!("Show - S01E0{n}.mkv")))
            .status()
            .unwrap()
            .success();
        assert!(ok);
    };
    // One episode first: nothing to compare it with yet.
    make(1, 0);

    let h = Harness::new().await;
    let lib = h
        .state
        .db
        .create_library(
            "Shows",
            Some("tvshows"),
            &[media.path().join("tv").to_string_lossy().into_owned()],
            &json!({}),
        )
        .await
        .unwrap();
    h.state.refresher.refresh_library(lib.id).await.unwrap();
    let cache = tempfile::tempdir().unwrap();
    let detector = jf_segments::detector::Detector::new(
        h.state.db.clone(),
        std::path::Path::new("ffmpeg"),
        cache.path(),
    );
    assert_eq!(detector.run_pass().await.unwrap(), 1);
    let eps = h
        .get("/Items?Recursive=true&IncludeItemTypes=Episode")
        .await;
    let e1 = eps["Items"][0]["Id"].as_str().unwrap().to_owned();
    let segs = h.get(&format!("/MediaSegments/{e1}")).await;
    assert_eq!(segs["TotalRecordCount"], 0);

    // Two more arrive; the first episode gets its intro from them.
    make(2, 40);
    make(3, 60);
    h.state.refresher.refresh_library(lib.id).await.unwrap();
    assert_eq!(detector.run_pass().await.unwrap(), 1);
    // Nothing left to do the second time.
    assert_eq!(detector.run_pass().await.unwrap(), 0);
    let segs = h.get(&format!("/MediaSegments/{e1}")).await;
    assert_eq!(segs["Items"][0]["Type"], "Intro", "{segs}");

    let eps = h
        .get("/Items?Recursive=true&IncludeItemTypes=Episode&SortBy=IndexNumber")
        .await;
    let e2 = eps["Items"][1]["Id"].as_str().unwrap().to_owned();
    let segs = h.get(&format!("/MediaSegments/{e2}")).await;
    let items = segs["Items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{segs}");
    let intro = &items[0];
    assert_eq!(intro["Type"], "Intro");
    assert_eq!(intro["ItemId"], e2.as_str());
    let secs = |v: &Value| v.as_i64().unwrap() as f64 / 1e7;
    assert!((secs(&intro["StartTicks"]) - 40.0).abs() < 2.0, "{intro}");
    assert!((secs(&intro["EndTicks"]) - 70.0).abs() < 2.0, "{intro}");
    assert_eq!(items[1]["Type"], "Outro");
    let only = h
        .get(&format!("/MediaSegments/{e2}?includeSegmentTypes=Outro"))
        .await;
    assert_eq!(only["TotalRecordCount"], 1);

    let (_, info) = h
        .call(
            "POST",
            &format!("/Items/{e2}/PlaybackInfo?UserId={}", h.user),
            None,
        )
        .await;
    assert_eq!(info["MediaSources"][0]["HasSegments"], true);
}

#[tokio::test]
async fn collections_group_movies_and_show_as_a_view() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    touch(m, "movies/Aliens (1986)/Aliens (1986).mkv");
    touch(m, "movies/Heat (1995)/Heat (1995).mkv");
    let h = Harness::new().await;
    let path = m.join("movies").to_string_lossy().replace('/', "%2F");
    let (st, _) = h
        .call(
            "POST",
            &format!("/Library/VirtualFolders?collectionType=movies&name=Movies&paths={path}"),
            None,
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
    let movies = h
        .get("/Items?Recursive=true&IncludeItemTypes=Movie&SortBy=SortName")
        .await;
    let id = |i: usize| movies["Items"][i]["Id"].as_str().unwrap().to_owned();
    let (alien, aliens) = (id(0), id(1));

    // No collections yet: no Collections view.
    assert_eq!(names(&h.get("/UserViews").await), ["Movies"]);

    let (st, created) = h
        .call(
            "POST",
            &format!("/Collections?Name=Alien%20Collection&Ids={aliens},{alien}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{created}");
    let c = created["Id"].as_str().unwrap().to_owned();

    // Jellyfin's own Collections library adds no second, empty view, and
    // scanning it is a no-op; asking for a new one adds nothing either.
    h.state
        .db
        .create_library("Collections", Some("boxsets"), &[], &json!({}))
        .await
        .unwrap();
    let (st, _) = h
        .call(
            "POST",
            "/Library/VirtualFolders?Name=Sets&CollectionType=boxsets",
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(
        h.state
            .db
            .libraries()
            .await
            .unwrap()
            .iter()
            .all(|l| l.name != "Sets")
    );
    let views = h.get("/UserViews?Fields=ChildCount").await;
    assert_eq!(names(&views), ["Movies", "Collections"]);
    let boxsets = h.state.db.libraries().await.unwrap();
    let boxsets = boxsets.iter().find(|l| l.name == "Collections").unwrap();
    h.state.refresher.refresh_library(boxsets.id).await.unwrap();
    assert_eq!(views["Items"][1]["CollectionType"], "boxsets");
    // Library management still lists only real libraries.
    assert_eq!(names(&h.get("/Library/MediaFolders").await), ["Movies"]);

    let folder = views["Items"][1]["Id"].as_str().unwrap().to_owned();
    let sets = h
        .get(&format!(
            "/Items?ParentId={folder}&Recursive=true&IncludeItemTypes=BoxSet&Fields=ChildCount"
        ))
        .await;
    assert_eq!(names(&sets), ["Alien Collection"]);
    assert_eq!(sets["Items"][0]["Type"], "BoxSet");
    assert_eq!(sets["Items"][0]["ChildCount"], 2);

    let members = h
        .get(&format!("/Items?ParentId={c}&SortBy=ProductionYear"))
        .await;
    assert_eq!(names(&members), ["Alien", "Aliens"]);

    let (st, _) = h
        .call(
            "DELETE",
            &format!("/Collections/{c}/Items?Ids={alien}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = h
        .call(
            "POST",
            &format!("/Collections/{c}/Items?Ids={}", id(2)),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let members = h.get(&format!("/Items?ParentId={c}&SortBy=SortName")).await;
    assert_eq!(names(&members), ["Aliens", "Heat"]);

    // Marking the collection watched marks its members.
    let (st, _) = h.call("POST", &format!("/UserPlayedItems/{c}"), None).await;
    assert_eq!(st, StatusCode::OK);
    let members = h.get(&format!("/Items?ParentId={c}&SortBy=SortName")).await;
    assert_eq!(members["Items"][0]["UserData"]["Played"], true);
    assert_eq!(members["Items"][1]["UserData"]["Played"], true);

    // A movie isn't a collection.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Collections/{alien}/Items?Ids={aliens}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn people_studios_and_search() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    std::fs::write(
        m.join("movies/Alien (1979)/movie.nfo"),
        "<movie><title>Alien</title><year>1979</year><studio>20th Century Fox</studio>\
         <genre>Horror</genre><actor><name>Sigourney Weaver</name><role>Ripley</role></actor>\
         <director>Ridley Scott</director></movie>",
    )
    .unwrap();
    touch(m, "movies/Heat (1995)/Heat (1995).mkv");
    let h = Harness::new().await;
    let path = m.join("movies").to_string_lossy().replace('/', "%2F");
    let (st, _) = h
        .call(
            "POST",
            &format!("/Library/VirtualFolders?collectionType=movies&name=Movies&paths={path}"),
            None,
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

    let people = h.get("/Persons?SearchTerm=weav").await;
    assert_eq!(names(&people), ["Sigourney Weaver"]);
    assert_eq!(people["Items"][0]["Type"], "Person");
    let directors = h.get("/Persons?PersonTypes=Director").await;
    assert_eq!(names(&directors), ["Ridley Scott"]);

    // A person's page and filmography, by the id in the movie's People.
    let alien = h
        .get("/Items?Recursive=true&SearchTerm=alien&Fields=People")
        .await;
    let pid = alien["Items"][0]["People"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["Name"] == "Sigourney Weaver")
        .unwrap()["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    let p = h.get(&format!("/Users/{}/Items/{pid}", h.user)).await;
    assert_eq!(
        (p["Name"].as_str(), p["Type"].as_str()),
        (Some("Sigourney Weaver"), Some("Person"))
    );
    let films = h
        .get(&format!("/Items?PersonIds={pid}&IncludeItemTypes=Movie"))
        .await;
    assert_eq!(names(&films), ["Alien"]);

    // Studios and genres the same way.
    assert_eq!(names(&h.get("/Studios").await), ["20th Century Fox"]);
    let sid = crate_name_id("Studio", "20th century fox");
    let by_studio = h.get(&format!("/Items?StudioIds={sid}")).await;
    assert_eq!(names(&by_studio), ["Alien"]);
    let g = h.get("/Genres/Horror").await;
    assert_eq!(g["Type"], "Genre");
    // An unknown id matches nothing rather than everything.
    let none = h
        .get("/Items?PersonIds=00000000000000000000000000000001&Recursive=true")
        .await;
    assert_eq!(none["TotalRecordCount"], 0);

    // Search hints: titles and people.
    let hints = h.get("/Search/Hints?SearchTerm=ri&Limit=10").await;
    let found: Vec<&str> = hints["SearchHints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["Name"].as_str().unwrap())
        .collect();
    assert!(found.contains(&"Ridley Scott"), "{found:?}");
    let hints = h.get("/Search/Hints?SearchTerm=heat").await;
    assert_eq!(hints["SearchHints"][0]["Name"], "Heat");
    assert_eq!(hints["SearchHints"][0]["Type"], "Movie");
}

fn crate_name_id(kind: &str, name: &str) -> String {
    jf_db::name_id(kind.parse().unwrap(), name).to_string()
}

#[tokio::test]
async fn admin_manages_users() {
    let h = Harness::new().await;
    // Create a user with a password, as the dashboard does.
    let (st, u) = h
        .call(
            "POST",
            "/Users/New",
            Some(json!({"Name": "kid", "Password": "pw1"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{u}");
    let kid = u["Id"].as_str().unwrap().to_owned();
    assert_eq!(u["Policy"]["IsAdministrator"], false);
    assert_eq!(u["HasPassword"], true);

    // The kid signs in.
    let login = |pw: &'static str| {
        h.call(
            "POST",
            "/Users/AuthenticateByName",
            Some(json!({"Username": "kid", "Pw": pw})),
        )
    };
    let (st, _) = login("pw1").await;
    assert_eq!(st, StatusCode::OK);

    // Policy: limit to no libraries, keep other fields.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Users/{kid}/Policy"),
            Some(json!({"EnableAllFolders": false, "EnabledFolders": []})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let u = h.get(&format!("/Users/{kid}")).await;
    assert_eq!(u["Policy"]["EnableAllFolders"], false);
    assert_eq!(u["Policy"]["IsAdministrator"], false);

    // Settings, rename.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Users/{kid}/Configuration"),
            Some(json!({"SubtitleLanguagePreference": "eng", "HidePlayedInLatest": false})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = h
        .call(
            "POST",
            &format!("/Users/{kid}"),
            Some(json!({"Name": "Kiddo"})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let u = h.get(&format!("/Users/{kid}")).await;
    assert_eq!(u["Name"], "Kiddo");
    // Sonarr/Radarr notify after an import; the scan is queued.
    for path in [
        "/Library/Media/Updated",
        "/Library/Series/Updated",
        "/Library/Movies/Added",
    ] {
        let (st, _) = h
            .call(
                "POST",
                path,
                Some(json!({"Updates": [{"Path": "/media/x.mkv", "UpdateType": "Created"}]})),
            )
            .await;
        assert_eq!(st, StatusCode::NO_CONTENT, "{path}");
    }
    // 12.x clients (web's user editor) send the id as `?userId=`.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Users?userId={kid}"),
            Some(json!({"Name": "Kiddo2"})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(h.get(&format!("/Users/{kid}")).await["Name"], "Kiddo2");
    let (st, _) = h
        .call(
            "POST",
            &format!("/Users?userId={kid}"),
            Some(json!({"Name": "Kiddo"})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let u = h.get(&format!("/Users/{kid}")).await;
    assert_eq!(u["Name"], "Kiddo");
    assert_eq!(u["Configuration"]["SubtitleLanguagePreference"], "eng");
    assert_eq!(u["Configuration"]["HidePlayedInLatest"], false);

    // An admin resets a password; then sets a new one.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Users/{kid}/Password"),
            Some(json!({"NewPw": "pw2"})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let login = |pw: &'static str| {
        h.call(
            "POST",
            "/Users/AuthenticateByName",
            Some(json!({"Username": "Kiddo", "Pw": pw})),
        )
    };
    assert_eq!(login("pw1").await.0, StatusCode::UNAUTHORIZED);
    let (st, signed_in) = login("pw2").await;
    assert_eq!(st, StatusCode::OK);

    // A reset signs the user out everywhere.
    let device = Harness {
        token: signed_in["AccessToken"].as_str().unwrap().to_owned(),
        user: kid.to_string(),
        state: h.state.clone(),
        svc: h.svc.clone(),
        _cache: tempfile::tempdir().unwrap(),
    };
    assert_eq!(
        device.call("GET", "/Users/Me", None).await.0,
        StatusCode::OK
    );
    let (st, _) = h
        .call(
            "POST",
            &format!("/Users/{kid}/Password"),
            Some(json!({"ResetPassword": true})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(
        device.call("GET", "/Users/Me", None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (st, _) = h
        .call(
            "POST",
            &format!("/Users/{kid}/Password"),
            Some(json!({"NewPw": "pw2"})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // The only admin can't remove their own admin rights or be deleted.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Users/{}/Policy", h.user),
            Some(json!({"IsAdministrator": false})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = h.call("DELETE", &format!("/Users/{}", h.user), None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Disabling signs the user out and blocks sign-in; deleting removes them.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Users/{kid}/Policy"),
            Some(json!({"IsDisabled": true})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_ne!(login("pw2").await.0, StatusCode::OK);
    let (st, _) = h.call("DELETE", &format!("/Users/{kid}"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = h.call("GET", &format!("/Users/{kid}"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn dashboard_keys_devices_settings_tasks_and_editing() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    let h = Harness::new().await;

    // API keys.
    let (st, _) = h.call("POST", "/Auth/Keys?App=Sonarr", None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let keys = h.get("/Auth/Keys").await;
    assert_eq!(keys["Items"][0]["AppName"], "Sonarr");
    let key = keys["Items"][0]["AccessToken"].as_str().unwrap().to_owned();
    let (st, _) = h
        .call("GET", &format!("/System/Info?api_key={key}"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = h.call("DELETE", &format!("/Auth/Keys/{key}"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(h.get("/Auth/Keys").await["TotalRecordCount"], 0);

    // Devices: the harness's own login is one.
    let devices = h.get("/Devices").await;
    assert_eq!(devices["Items"][0]["Id"], "dev-1");
    assert_eq!(devices["Items"][0]["LastUserName"], "admin");

    // Server settings round-trip and update the server name.
    let mut cfg = h.get("/System/Configuration").await;
    cfg["ServerName"] = "kenmore".into();
    cfg["EnableFolderView"] = true.into();
    let (st, _) = h.call("POST", "/System/Configuration", Some(cfg)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let cfg = h.get("/System/Configuration").await;
    assert_eq!(
        (
            cfg["ServerName"].as_str(),
            cfg["EnableFolderView"].as_bool()
        ),
        (Some("kenmore"), Some(true))
    );
    assert_eq!(h.get("/System/Info/Public").await["ServerName"], "kenmore");
    let (st, _) = h
        .call(
            "POST",
            "/System/Configuration/network",
            Some(json!({"EnableHttps": false})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(
        h.get("/System/Configuration/network").await["EnableHttps"],
        false
    );

    // Library + the scan task.
    let path = m.join("movies").to_string_lossy().replace('/', "%2F");
    let (st, _) = h
        .call(
            "POST",
            &format!("/Library/VirtualFolders?collectionType=movies&name=Movies&paths={path}&refreshLibrary=false"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let tasks = h.get("/ScheduledTasks").await;
    let task = tasks[0]["Id"].as_str().unwrap().to_owned();
    let (st, _) = h
        .call("POST", &format!("/ScheduledTasks/Running/{task}"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let mut movies = Value::Null;
    for _ in 0..100 {
        movies = h.get("/Items?Recursive=true&IncludeItemTypes=Movie").await;
        if movies["TotalRecordCount"] == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let id = movies["Items"][0]["Id"].as_str().unwrap().to_owned();

    // Seerr signs in with an API key alone, no user.
    let (st, _) = h.call("POST", "/Auth/Keys?App=Seerr", None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let seerr = Harness {
        token: h.get("/Auth/Keys").await["Items"][0]["AccessToken"]
            .as_str()
            .unwrap()
            .to_owned(),
        user: String::new(),
        state: h.state.clone(),
        svc: h.svc.clone(),
        _cache: tempfile::tempdir().unwrap(),
    };
    assert_eq!(
        seerr.get("/Library/MediaFolders").await["TotalRecordCount"],
        1
    );
    assert_eq!(seerr.get("/Users").await[0]["Name"], "admin");
    let found = seerr
        .get(&format!("/Items?Ids={id}&Fields=ProviderIds,MediaSources"))
        .await;
    assert_eq!(found["Items"][0]["Id"], id.as_str());
    assert!(found["Items"][0]["MediaSources"].is_array(), "{found}");

    // The metadata editor.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Items/{id}"),
            Some(json!({
                "Id": id, "Name": "Alien (Director's Cut)", "Overview": "In space...",
                "ProductionYear": 1979, "Genres": ["Horror", "Sci-Fi"],
                "People": [{"Name": "Sigourney Weaver", "Type": "Actor", "Role": "Ripley"}],
                "ProviderIds": {"Tmdb": "348"}, "LockData": true,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let item = h.get(&format!("/Users/{}/Items/{id}", h.user)).await;
    assert_eq!(item["Name"], "Alien (Director's Cut)");
    assert_eq!(item["Overview"], "In space...");
    assert_eq!(item["Genres"], json!(["Horror", "Sci-Fi"]));
    assert_eq!(item["People"][0]["Role"], "Ripley");
    assert_eq!(item["ProviderIds"]["Tmdb"], "348");
    assert_eq!(item["LockData"], true);

    // Clearing a field or a provider id sticks.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Items/{id}"),
            Some(json!({
                "Id": id, "Name": "Alien (Director's Cut)", "ProductionYear": null,
                "ProviderIds": {"Tmdb": ""}, "LockData": false,
            })),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let item = h.get(&format!("/Users/{}/Items/{id}", h.user)).await;
    assert!(
        item.get("ProductionYear").is_none_or(Value::is_null),
        "{item}"
    );
    assert!(item["ProviderIds"].get("Tmdb").is_none(), "{item}");
    assert_eq!(item["Overview"], "In space...");
    assert_eq!(item["LockData"], false);

    // "Refresh metadata" answers at once and runs in the background.
    for q in [
        "MetadataRefreshMode=FullRefresh&ReplaceAllMetadata=true",
        "MetadataRefreshMode=Default",
        "MetadataRefreshMode=None",
    ] {
        let (st, _) = h
            .call("POST", &format!("/Items/{id}/Refresh?{q}"), None)
            .await;
        assert_eq!(st, StatusCode::NO_CONTENT, "{q}");
    }

    // Media can't be deleted; collections can.
    let (st, _) = h.call("DELETE", &format!("/Items/{id}"), None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (_, c) = h
        .call("POST", &format!("/Collections?Name=Set&Ids={id}"), None)
        .await;
    let c = c["Id"].as_str().unwrap().to_owned();
    let (st, _) = h.call("DELETE", &format!("/Items/{c}"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(
        h.get(&format!("/Items/{id}")).await["Name"],
        "Alien (Director's Cut)"
    );

    // Pages with nothing to show answer, not 404.
    assert_eq!(h.get("/Plugins").await, json!([]));
    assert_eq!(
        h.get("/System/ActivityLog/Entries").await["TotalRecordCount"],
        0
    );
}

#[tokio::test]
async fn item_filters_sorts_and_years() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    touch(m, "movies/Alien (1979)/Alien (1979)-trailer.mkv");
    std::fs::write(
        m.join("movies/Alien (1979)/movie.nfo"),
        "<movie><title>Alien</title><year>1979</year><mpaa>R</mpaa><rating>8.5</rating>\
         <plot>In space no one can hear you scream.</plot><imdbid>tt0078748</imdbid>\
         <premiered>1979-05-25</premiered><tag>Classic</tag></movie>",
    )
    .unwrap();
    touch(m, "movies/Heat (1995)/Heat (1995).mkv");
    std::fs::write(
        m.join("movies/Heat (1995)/movie.nfo"),
        "<movie><title>Heat</title><year>1995</year><mpaa>PG-13</mpaa><rating>7.0</rating></movie>",
    )
    .unwrap();
    touch(m, "movies/Up (2009)/Up (2009).mkv");
    let h = Harness::new().await;
    let path = m.join("movies").to_string_lossy().replace('/', "%2F");
    let (st, _) = h
        .call(
            "POST",
            &format!("/Library/VirtualFolders?collectionType=movies&name=Movies&paths={path}"),
            None,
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
    let base =
        format!("/Items?ParentId={lib}&Recursive=true&IncludeItemTypes=Movie&SortBy=SortName");
    let q = |extra: &str| format!("{base}&{extra}");
    let all = h.get(&base).await;
    assert_eq!(names(&all), ["Alien", "Heat", "Up"]);
    let id = |i: usize| all["Items"][i]["Id"].as_str().unwrap().to_owned();
    let (alien, heat, up) = (id(0), id(1), id(2));

    for (extra, want) in [
        ("MinCommunityRating=8", vec!["Alien"]),
        ("HasOverview=true", vec!["Alien"]),
        ("HasOverview=false", vec!["Heat", "Up"]),
        ("HasImdbId=true", vec!["Alien"]),
        ("HasTrailer=true", vec!["Alien"]),
        ("HasTrailer=false", vec!["Heat", "Up"]),
        ("HasOfficialRating=false", vec!["Up"]),
        // Unrated items pass a parental range, as upstream.
        ("MaxOfficialRating=PG-13", vec!["Heat", "Up"]),
        ("MinOfficialRating=R", vec!["Alien", "Up"]),
        ("HasParentalRating=true", vec!["Alien", "Heat"]),
        (
            "MinPremiereDate=1979-01-01T00:00:00Z&MaxPremiereDate=1980-01-01",
            vec!["Alien"],
        ),
        ("Tags=classic", vec!["Alien"]),
        ("IsSports=true", vec![]),
        ("IsMovie=true", vec!["Alien", "Heat", "Up"]),
        ("Is3D=true", vec![]),
        ("LocationTypes=Virtual", vec![]),
    ] {
        assert_eq!(names(&h.get(&q(extra)).await), want, "{extra}");
    }
    let ex = h.get(&q(&format!("ExcludeItemIds={alien}"))).await;
    assert_eq!(names(&ex), ["Heat", "Up"]);

    // Previous, the item, next.
    let adj = h.get(&q(&format!("AdjacentTo={heat}"))).await;
    assert_eq!(names(&adj), ["Alien", "Heat", "Up"]);
    let adj = h.get(&q(&format!("AdjacentTo={up}"))).await;
    assert_eq!(names(&adj), ["Heat", "Up"]);

    // Likes and dislikes come from the user's rating.
    let (st, _) = h
        .call("POST", &format!("/UserItems/{up}/Rating?Likes=true"), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = h
        .call(
            "POST",
            &format!("/UserItems/{heat}/Rating?Likes=false"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(names(&h.get(&q("Filters=Likes")).await), ["Up"]);
    assert_eq!(names(&h.get(&q("Filters=Dislikes")).await), ["Heat"]);
    let fav = h
        .get(&format!(
            "{base}&SortBy=IsFavoriteOrLiked,SortName&SortOrder=Descending,Ascending"
        ))
        .await;
    assert_eq!(names(&fav)[0], "Up");

    // Years in the library.
    let years = h.get(&format!("/Years?ParentId={lib}")).await;
    assert_eq!(names(&years), ["1979", "1995", "2009"]);
    assert_eq!(years["Items"][0]["Type"], "Year");
    let y = h.get("/Years/1995").await;
    assert_eq!(y["Id"], years["Items"][1]["Id"]);

    // Collections stand in for their movies when asked.
    let (st, _) = h
        .call(
            "POST",
            &format!("/Collections?Name=Alien%20Collection&Ids={alien}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let collapsed = h.get(&q("CollapseBoxSetItems=true")).await;
    assert_eq!(names(&collapsed), ["Alien Collection", "Heat", "Up"]);
    assert_eq!(collapsed["TotalRecordCount"], 3);
    // Not by default, and never while filtering.
    assert_eq!(names(&h.get(&base).await), ["Alien", "Heat", "Up"]);
    let filtered = h.get(&q("CollapseBoxSetItems=true&HasTrailer=true")).await;
    assert_eq!(names(&filtered), ["Alien"]);

    // No trailer items in a movie library.
    let trailers = h.get("/Trailers").await;
    assert_eq!(trailers["TotalRecordCount"], 0);
}

#[tokio::test]
async fn home_screen_follows_user_settings() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    touch(m, "movies/Alien (1979)/theme.mp3");
    std::fs::write(
        m.join("movies/Alien (1979)/movie.nfo"),
        "<movie><title>Alien</title><genre>Horror</genre><tag>Classic</tag>\
         <studio>Brandywine</studio><actor><name>Sigourney Weaver</name></actor>\
         <director>Ridley Scott</director></movie>",
    )
    .unwrap();
    touch(m, "movies/Heat (1995)/Heat (1995).mkv");
    for e in 1..=4 {
        touch(m, &format!("tv/Show/Season 1/Show S01E0{e}.mkv"));
    }
    let h = Harness::new().await;
    let mut libs = Vec::new();
    for (name, ty, dir) in [("Movies", "movies", "movies"), ("Shows", "tvshows", "tv")] {
        let path = m.join(dir).to_string_lossy().replace('/', "%2F");
        let (st, _) = h
            .call(
                "POST",
                &format!("/Library/VirtualFolders?collectionType={ty}&name={name}&paths={path}"),
                None,
            )
            .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    }
    for f in h.get("/Library/VirtualFolders").await.as_array().unwrap() {
        let id = f["ItemId"].as_str().unwrap().to_owned();
        h.state
            .refresher
            .refresh_library(id.parse().unwrap())
            .await
            .unwrap();
        libs.push(id);
    }
    let (movies_lib, tv_lib) = (libs[0].clone(), libs[1].clone());
    let user: jf_core::id::JfId = h.user.parse().unwrap();
    let eps = h
        .get("/Items?Recursive=true&IncludeItemTypes=Episode&SortBy=IndexNumber")
        .await;
    let ep = |i: usize| -> jf_core::id::JfId {
        eps["Items"][i]["Id"].as_str().unwrap().parse().unwrap()
    };
    let series = eps["Items"][0]["SeriesId"].as_str().unwrap().to_owned();
    let movies = h.get("/Items?Recursive=true&IncludeItemTypes=Movie").await;
    let alien = movies["Items"][0]["Id"].as_str().unwrap().to_owned();
    let heat = movies["Items"][1]["Id"].as_str().unwrap().to_owned();

    // Views: hidden ones go, unless asked for; the user's order wins.
    let config = |c: Value| {
        let h = &h;
        async move {
            let (st, v) = h
                .call("POST", &format!("/Users/{}/Configuration", h.user), Some(c))
                .await;
            assert_eq!(st, StatusCode::NO_CONTENT, "{v}");
        }
    };
    config(json!({"OrderedViews": [tv_lib], "MyMediaExcludes": []})).await;
    assert_eq!(names(&h.get("/UserViews").await), ["Shows", "Movies"]);
    config(json!({"MyMediaExcludes": [movies_lib]})).await;
    assert_eq!(names(&h.get("/UserViews").await), ["Shows"]);
    assert_eq!(
        names(&h.get("/UserViews?IncludeHidden=true").await),
        ["Movies", "Shows"]
    );
    // Library management still lists everything.
    assert_eq!(
        names(&h.get("/Library/MediaFolders").await),
        ["Movies", "Shows"]
    );

    // Latest: played items hidden by default, shown when the user says so;
    // excluded libraries stay out.
    h.state
        .db
        .set_played(user, heat.parse().unwrap(), true, None)
        .await
        .unwrap();
    let latest = h.get("/Items/Latest?IncludeItemTypes=Movie").await;
    let latest_names = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|i| i["Name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(latest_names(&latest), ["Alien"]);
    config(json!({"HidePlayedInLatest": false})).await;
    let latest = h.get("/Items/Latest?IncludeItemTypes=Movie").await;
    assert_eq!(latest_names(&latest).len(), 2);
    let latest = h
        .get("/Items/Latest?IncludeItemTypes=Movie&IsPlayed=false")
        .await;
    assert_eq!(latest_names(&latest), ["Alien"]);
    config(json!({"LatestItemsExcludes": [movies_lib]})).await;
    let latest = h.get("/Items/Latest").await;
    assert!(
        latest_names(&latest)
            .iter()
            .all(|n| n != "Alien" && n != "Heat"),
        "{latest}"
    );

    // Next up: episode 2 after watching 1; a started episode 2 is left to
    // Continue Watching without EnableResumable.
    h.state
        .db
        .set_played(user, ep(0), true, None)
        .await
        .unwrap();
    let next = h.get(&format!("/Shows/NextUp?SeriesId={series}")).await;
    assert_eq!(next["Items"][0]["Id"], eps["Items"][1]["Id"]);
    h.state
        .db
        .set_progress(user, ep(1), 5_000_000)
        .await
        .unwrap();
    let next = h
        .get(&format!(
            "/Shows/NextUp?SeriesId={series}&EnableResumable=false"
        ))
        .await;
    assert_eq!(next["TotalRecordCount"], 0);
    // Rewatching: after a full watch, the next played episode after the
    // one watched last.
    for i in 1..4 {
        h.state
            .db
            .set_played(user, ep(i), true, None)
            .await
            .unwrap();
    }
    h.state
        .db
        .set_played(
            user,
            ep(0),
            true,
            Some(chrono::Utc::now() + chrono::Duration::minutes(5)),
        )
        .await
        .unwrap();
    let next = h.get("/Shows/NextUp").await;
    assert_eq!(next["TotalRecordCount"], 0);
    let next = h.get("/Shows/NextUp?EnableRewatching=true").await;
    assert_eq!(next["Items"][0]["Id"], eps["Items"][1]["Id"]);

    // Resume leaves out excluded kinds.
    h.state
        .db
        .set_played(user, ep(1), false, None)
        .await
        .unwrap();
    h.state
        .db
        .set_progress(user, ep(1), 5_000_000)
        .await
        .unwrap();
    let resume = h.get("/UserItems/Resume").await;
    assert_eq!(resume["TotalRecordCount"], 1);
    let resume = h.get("/UserItems/Resume?ExcludeItemTypes=Episode").await;
    assert_eq!(resume["TotalRecordCount"], 0);

    // Episodes: neighbours of one.
    let adj = h
        .get(&format!(
            "/Shows/{series}/Episodes?AdjacentTo={}",
            eps["Items"][2]["Id"].as_str().unwrap()
        ))
        .await;
    assert_eq!(adj["TotalRecordCount"], 3);
    assert_eq!(adj["Items"][0]["Id"], eps["Items"][1]["Id"]);
    let seasons = h
        .get(&format!("/Shows/{series}/Seasons?IsSpecialSeason=true"))
        .await;
    assert_eq!(seasons["TotalRecordCount"], 0);

    // Theme songs: the movie's own, and an episode inherits nothing here.
    let themes = h.get(&format!("/Items/{alien}/ThemeSongs")).await;
    assert_eq!(themes["TotalRecordCount"], 1);
    assert_eq!(themes["OwnerId"], alien.as_str());
    let media = h.get(&format!("/Items/{alien}/ThemeMedia")).await;
    assert_eq!(media["ThemeSongsResult"]["TotalRecordCount"], 1);
    assert_eq!(media["ThemeVideosResult"]["TotalRecordCount"], 0);
    // A theme song isn't a special feature.
    let extras = h.get(&format!("/Items/{alien}/SpecialFeatures")).await;
    assert_eq!(extras.as_array().unwrap().len(), 0);

    // Collections an item is in; deleting several at once.
    let (_, c) = h
        .call("POST", &format!("/Collections?Name=Set&Ids={alien}"), None)
        .await;
    let c = c["Id"].as_str().unwrap().to_owned();
    let of = h.get(&format!("/Items/{alien}/Collections")).await;
    assert_eq!(names(&of), ["Set"]);
    // A movie can't be deleted, so nothing is.
    let (st, _) = h
        .call("DELETE", &format!("/Items?Ids={c},{heat}"), None)
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(
        h.get(&format!("/Items/{alien}/Collections")).await["TotalRecordCount"],
        1
    );
    let (st, _) = h.call("DELETE", &format!("/Items?Ids={c}"), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(
        h.get(&format!("/Items/{alien}/Collections")).await["TotalRecordCount"],
        0
    );

    // People and studios: alphabet picker, roles, the item they're on.
    assert_eq!(
        names(&h.get("/Persons?NameStartsWith=s").await),
        ["Sigourney Weaver"]
    );
    assert_eq!(
        names(&h.get("/Persons?ExcludePersonTypes=Director").await),
        ["Sigourney Weaver"]
    );
    assert_eq!(
        names(&h.get("/Persons?NameLessThan=s").await),
        ["Ridley Scott"]
    );
    assert_eq!(
        h.get(&format!("/Persons?AppearsInItemId={heat}")).await["TotalRecordCount"],
        0
    );
    assert_eq!(
        names(&h.get("/Studios?ExcludeItemTypes=Movie").await),
        Vec::<String>::new()
    );

    // Search finds genres too; tags are filters.
    let hints = h.get("/Search/Hints?SearchTerm=horr").await;
    assert_eq!(hints["SearchHints"][0]["Type"], "Genre");
    let hints = h
        .get("/Search/Hints?SearchTerm=horr&IncludeGenres=false")
        .await;
    assert_eq!(hints["SearchHints"].as_array().unwrap().len(), 0);
    let f = h
        .get(&format!("/Items/Filters?ParentId={movies_lib}"))
        .await;
    assert_eq!(f["Tags"], json!(["Classic"]));

    // Counts of favourites.
    h.state
        .db
        .set_favorite(user, alien.parse().unwrap(), true)
        .await
        .unwrap();
    let counts = h.get("/Items/Counts?IsFavorite=true").await;
    assert_eq!(counts["MovieCount"], 1);
    assert_eq!(counts["EpisodeCount"], 0);

    // Nothing airs in the future here.
    let upcoming = h.get("/Shows/Upcoming").await;
    assert_eq!(upcoming["TotalRecordCount"], 0);
}

/// `MergeVersions` joins two movies into one with two sources, the link
/// survives a rescan, and `AlternateSources` splits them again.
#[tokio::test]
async fn merge_and_split_versions() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    touch(
        m,
        "movies/Alien Directors Cut (2003)/Alien Directors Cut (2003).mkv",
    );
    touch(m, "movies/Heat (1995)/Heat (1995).mkv");
    let h = Harness::new().await;
    let path = m.join("movies").to_string_lossy().replace('/', "%2F");
    let (st, _) = h
        .call(
            "POST",
            &format!("/Library/VirtualFolders?collectionType=movies&name=Movies&paths={path}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let lib: jf_core::id::JfId = h.get("/Library/VirtualFolders").await[0]["ItemId"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    h.state.refresher.refresh_library(lib).await.unwrap();
    let list = "/Items?Recursive=true&IncludeItemTypes=Movie&SortBy=SortName&Fields=MediaSources";
    let movies = h.get(list).await;
    assert_eq!(names(&movies), ["Alien", "Alien Directors Cut", "Heat"]);
    let id = |i: usize| movies["Items"][i]["Id"].as_str().unwrap().to_owned();
    let (a, b) = (id(0), id(1));

    let (st, _) = h
        .call("POST", &format!("/Videos/MergeVersions?Ids={a}"), None)
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = h
        .call("POST", &format!("/Videos/MergeVersions?Ids={a},{b}"), None)
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let check_merged = |v: &Value| {
        assert_eq!(v["Items"].as_array().unwrap().len(), 2, "{v}");
        let merged = &v["Items"][0];
        assert_eq!(
            merged["MediaSources"].as_array().unwrap().len(),
            2,
            "{merged}"
        );
        // A merged version is a "Grouping" source, as upstream marks it.
        assert_eq!(merged["MediaSources"][0]["Type"], "Default", "{merged}");
        assert_eq!(merged["MediaSources"][1]["Type"], "Grouping", "{merged}");
    };
    check_merged(&h.get(list).await);

    // A rescan keeps the merge, also when the files changed.
    for f in [
        "Alien (1979)/Alien (1979).mkv",
        "Alien Directors Cut (2003)/Alien Directors Cut (2003).mkv",
    ] {
        std::fs::write(m.join("movies").join(f), b"changed").unwrap();
    }
    h.state.refresher.refresh_library(lib).await.unwrap();
    check_merged(&h.get(list).await);

    // Split again.
    let primary = h.get(list).await["Items"][0]["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (st, _) = h
        .call(
            "DELETE",
            &format!("/Videos/{primary}/AlternateSources"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(names(&h.get(list).await).len(), 3);
    h.state.refresher.refresh_library(lib).await.unwrap();
    assert_eq!(names(&h.get(list).await).len(), 3);
}

/// The "Version" menu: every file of a movie or episode is a media
/// source, named and ordered as Jellyfin 12.4 does (checked against a real
/// server), and the version a viewer picks is the one served, whether the
/// client names it in the query (Android TV) or the body (Jellyfin Web).
#[tokio::test]
async fn versions_are_named_ordered_and_picked() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    for f in [
        "movies/Ted (2012)/Ted (2012).mkv",
        "movies/Ted (2012)/Ted (2012) - 2160p.mkv",
        "movies/Ted (2012)/Ted (2012) - Unrated Edition.mkv",
        "movies/Ted (2012)/Ted (2012) - 1080p.mp4",
        "movies/Eps (2006)/Eps (2006).mkv",
        "movies/Eps (2006)/Eps (2006).3D.SBS.mkv",
        "tv/Show (2020)/Season 01/Show S01E01 - 1080p.mkv",
        "tv/Show (2020)/Season 01/Show S01E01 - 720p.mkv",
        "tv/Show (2020)/Season 01/Show S01E02.mkv",
    ] {
        touch(m, f);
    }
    std::fs::write(
        m.join("tv/Show (2020)/Season 01/Show S01E01 - 720p.mkv"),
        b"the 720p file",
    )
    .unwrap();
    let h = Harness::new().await;
    for (name, kind, sub) in [("Movies", "movies", "movies"), ("Shows", "tvshows", "tv")] {
        let lib = h
            .state
            .db
            .create_library(
                name,
                Some(kind),
                &[m.join(sub).to_string_lossy().into_owned()],
                &json!({}),
            )
            .await
            .unwrap();
        h.state.refresher.refresh_library(lib.id).await.unwrap();
    }
    let sources = |item: &Value| -> Vec<(String, String, String)> {
        item["MediaSources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                (
                    s["Name"].as_str().unwrap().to_owned(),
                    s["Type"].as_str().unwrap().to_owned(),
                    s["Id"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    let named =
        |item: &Value| -> Vec<String> { sources(item).into_iter().map(|(n, _, _)| n).collect() };
    let list = h
        .get("/Items?Recursive=true&IncludeItemTypes=Movie,Episode&SortBy=SortName&Fields=MediaSources,MediaSourceCount")
        .await;
    let items = list["Items"].as_array().unwrap();
    assert_eq!(items.len(), 4, "{list}");
    let by_path = |end: &str| {
        items
            .iter()
            .find(|i| {
                i["MediaSources"][0]["Path"]
                    .as_str()
                    .is_some_and(|p| p.ends_with(end))
            })
            .unwrap_or_else(|| panic!("no item for {end}"))
    };
    let ted = by_path("Ted (2012).mkv");
    assert_eq!(
        named(ted),
        ["Ted (2012)", "2160p", "1080p", "Unrated Edition"]
    );
    assert_eq!(ted["MediaSourceCount"], 4);
    assert_eq!(
        named(by_path("Eps (2006).mkv")),
        ["Eps (2006)", "3D.SBS/3D"]
    );
    let ep = by_path("Show S01E01 - 1080p.mkv");
    assert_eq!(named(ep), ["1080p", "720p"]);
    assert_eq!(named(by_path("Show S01E02.mkv")), ["Show S01E02"]);
    assert!(by_path("Show S01E02.mkv").get("MediaSourceCount").is_none());

    // Opening another version lists it first.
    let alt = sources(ted)[1].2.clone();
    let alt_item = h
        .get(&format!(
            "/Users/{}/Items/{alt}?Fields=MediaSources",
            h.user
        ))
        .await;
    assert_eq!(
        named(&alt_item),
        ["2160p", "Ted (2012)", "1080p", "Unrated Edition"]
    );

    // Picking a version: PlaybackInfo answers with that source only.
    let ep_id = ep["Id"].as_str().unwrap();
    let ep_alt = sources(ep)[1].2.clone();
    for (uri, body) in [
        (
            format!("/Items/{ep_id}/PlaybackInfo?UserId={}", h.user),
            json!({"MediaSourceId": ep_alt, "DeviceProfile": {}}),
        ),
        (
            format!(
                "/Items/{ep_id}/PlaybackInfo?UserId={}&MediaSourceId={ep_alt}",
                h.user
            ),
            json!({"DeviceProfile": {}}),
        ),
    ] {
        let (st, info) = h.call("POST", &uri, Some(body)).await;
        assert_eq!(st, StatusCode::OK, "{info}");
        let ids: Vec<&str> = info["MediaSources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["Id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, [ep_alt.as_str()], "{uri}");
    }

    // And that version's file is what's streamed and downloaded.
    for uri in [
        format!("/Videos/{ep_id}/stream.mkv?Static=true&mediaSourceId={ep_alt}"),
        format!("/Items/{ep_alt}/Download"),
    ] {
        let (st, bytes, _) = h.raw("GET", &uri, None).await;
        assert_eq!(st, StatusCode::OK, "{uri}");
        assert_eq!(bytes, b"the 720p file", "{uri}");
    }
    // A version of something else is not.
    let (st, _, _) = h
        .raw(
            "GET",
            &format!(
                "/Videos/{}/stream?static=true&mediaSourceId={ep_alt}",
                ted["Id"].as_str().unwrap()
            ),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn home_rows_decay_dedupe_and_explain() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "movies/Alien (1979)/Alien (1979).mkv");
    touch(m, "movies/Heat (1995)/Heat (1995).mkv");
    for e in 1..=3 {
        touch(m, &format!("tv/Show/Season 1/Show S01E0{e}.mkv"));
        touch(m, &format!("tv/Old/Season 1/Old S01E0{e}.mkv"));
    }
    let h = Harness::new().await;
    for (name, ty, dir) in [("Movies", "movies", "movies"), ("Shows", "tvshows", "tv")] {
        let path = m.join(dir).to_string_lossy().replace('/', "%2F");
        let (st, _) = h
            .call(
                "POST",
                &format!("/Library/VirtualFolders?collectionType={ty}&name={name}&paths={path}"),
                None,
            )
            .await;
        assert_eq!(st, StatusCode::NO_CONTENT);
    }
    for f in h.get("/Library/VirtualFolders").await.as_array().unwrap() {
        let id = f["ItemId"].as_str().unwrap().to_owned();
        h.state
            .refresher
            .refresh_library(id.parse().unwrap())
            .await
            .unwrap();
    }
    let user: jf_core::id::JfId = h.user.parse().unwrap();
    let id_of = |v: &Value, name: &str| -> jf_core::id::JfId {
        v["Items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["Name"] == name || i["Path"].as_str().is_some_and(|p| p.ends_with(name)))
            .unwrap_or_else(|| panic!("{name} in {v}"))["Id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    };
    let all = h
        .get("/Items?Recursive=true&IncludeItemTypes=Movie,Episode&Fields=Path")
        .await;
    let (alien, heat) = (id_of(&all, "Alien"), id_of(&all, "Heat"));
    let (show1, show2) = (
        id_of(&all, "Show S01E01.mkv"),
        id_of(&all, "Show S01E02.mkv"),
    );
    let old1 = id_of(&all, "Old S01E01.mkv");
    let days_ago = |d: i64| Some(chrono::Utc::now() - chrono::Duration::days(d));
    let resume_at = |item, d| {
        let db = h.state.db.clone();
        async move {
            db.put_user_data(
                user,
                item,
                &jf_db::UserData {
                    playback_position_ticks: 6_000_000_000,
                    last_played_at: days_ago(d),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
    };
    resume_at(alien, 300).await; // untouched for months
    resume_at(heat, 2).await;
    resume_at(show1, 1).await;
    resume_at(show2, 3).await; // same show: one entry
    h.state
        .db
        .set_played(user, old1, true, days_ago(300))
        .await
        .unwrap();

    let resume = h.get("/UserItems/Resume?MediaTypes=Video&Limit=12").await;
    assert_eq!(resume["TotalRecordCount"], 2, "{resume}");
    assert_eq!(resume["Items"][0]["Id"], show1.to_n());
    assert_eq!(resume["Items"][1]["Id"], heat.to_n());
    // The old show's next episode is hidden: not watched in months.
    let next = h.get("/Shows/NextUp?Limit=24&EnableResumable=false").await;
    assert_eq!(next["TotalRecordCount"], 0, "{next}");

    let why = h.get("/HomeRows/Explain").await;
    assert_eq!(why["Enabled"], true);
    let reasons = |row: &str, id: jf_core::id::JfId| -> String {
        why[row]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["Id"] == id.to_n())
            .unwrap_or_else(|| panic!("{id} in {why}"))["Reasons"]
            .to_string()
    };
    assert!(reasons("Resume", alien).contains("untouched"));
    assert!(reasons("Resume", show2).contains("ranks higher"));
    assert_eq!(why["NextUp"].as_array().unwrap().len(), 1, "{why}");
    assert!(
        why["NextUp"][0]["Reasons"]
            .to_string()
            .contains("no episode watched")
    );

    // A configured time zone for habits: same rows.
    let (st, _) = h
        .call(
            "POST",
            "/System/Configuration",
            Some(json!({"HomeRowsTimeZone": "America/Los_Angeles"})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let resume = h.get("/UserItems/Resume?MediaTypes=Video&Limit=12").await;
    assert_eq!(resume["TotalRecordCount"], 2, "{resume}");

    // Switched off: upstream's lists, most recent first.
    let (st, _) = h
        .call(
            "POST",
            "/System/Configuration",
            Some(json!({"EnableSmartHomeRows": false})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let resume = h.get("/UserItems/Resume?MediaTypes=Video&Limit=12").await;
    assert_eq!(resume["TotalRecordCount"], 4, "{resume}");
    let next = h.get("/Shows/NextUp?Limit=24&EnableResumable=false").await;
    assert_eq!(next["TotalRecordCount"], 1, "{next}");
}

/// macOS `._` stubs and sample files next to a movie (as on kenmore) are
/// not offered as other versions of it.
#[tokio::test]
async fn stubs_and_samples_are_not_versions() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    let baby = "movies/Baby.Driver.2017.1080p.BluRay.x265.HEVC-PSA";
    for f in [
        "movies/Contact (1997) [1080p]/Contact (1997) [1080p].mp4".to_owned(),
        "movies/Contact (1997) [1080p]/._Contact (1997) [1080p].mp4".to_owned(),
        format!("{baby}/Baby.Driver.2017.1080p.BluRay.x265.HEVC-PSA.mkv"),
        format!("{baby}/Baby.Driver.2017.1080p.BluRay.x265.HEVC-PSA.sample.mkv"),
        format!("{baby}/Baby.Driver.2017.1080p.BluRay.x265.HEVC-PSA-sample.mkv"),
        format!("{baby}/sample.mkv"),
        format!("{baby}/._Baby.Driver.2017.1080p.BluRay.x265.HEVC-PSA.mkv"),
    ] {
        touch(m, &f);
    }
    let h = Harness::new().await;
    let lib = h
        .state
        .db
        .create_library(
            "Movies",
            Some("movies"),
            &[m.join("movies").to_string_lossy().into_owned()],
            &json!({}),
        )
        .await
        .unwrap();
    h.state.refresher.refresh_library(lib.id).await.unwrap();
    let list = h
        .get("/Items?Recursive=true&IncludeItemTypes=Movie&Fields=MediaSources,MediaSourceCount")
        .await;
    let items = list["Items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{list}");
    for item in items {
        let sources = item["MediaSources"].as_array().unwrap();
        assert_eq!(sources.len(), 1, "{item}");
        let path = sources[0]["Path"].as_str().unwrap();
        assert!(!path.contains("/._") && !path.contains("sample"), "{path}");
        assert!(item.get("MediaSourceCount").is_none(), "{item}");
    }
}
