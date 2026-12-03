//! MusicBrainz, Cover Art Archive and Discogs clients against a fake
//! server, plus retry-after handling.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use jf_providers::coverart::CoverArt;
use jf_providers::discogs::Discogs;
use jf_providers::http::Http;
use jf_providers::musicbrainz::MusicBrainz;
use serde_json::json;

const RELEASE: &str = "b84ee12a-09ef-421b-82de-0441a926375b";
const GROUP: &str = "b1392450-e666-3926-a536-22c65f834433";
const ARTIST: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

#[derive(Clone, Default)]
struct Fake {
    busy_left: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
}

type Q = Query<std::collections::HashMap<String, String>>;

async fn release(
    State(f): State<Fake>,
    Path(id): Path<String>,
    headers: HeaderMap,
    q: Q,
) -> Response {
    f.calls.fetch_add(1, Ordering::SeqCst);
    assert!(
        headers["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("jellyfin-rs/")
    );
    assert_eq!(q.get("fmt").map(String::as_str), Some("json"));
    // MusicBrainz answers 503 when a client goes too fast.
    if f.busy_left.load(Ordering::SeqCst) > 0 {
        f.busy_left.fetch_sub(1, Ordering::SeqCst);
        return (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "0")]).into_response();
    }
    if id != RELEASE {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "id": RELEASE, "title": "OK Computer", "date": "1997-05-21", "country": "GB",
        "artist-credit": [{"artist": {"id": ARTIST, "name": "Radiohead"}}],
        "release-group": {"id": GROUP, "first-release-date": "1997-05-21", "genres": []},
        "genres": [{"name": "alternative rock", "count": 3}]
    }))
    .into_response()
}

async fn release_search(q: Q) -> Response {
    let query = q.get("query").cloned().unwrap_or_default();
    assert_eq!(query, r#"release:"OK Computer" AND artist:"Radiohead""#);
    Json(json!({"releases": [
        {"id": "00000000-0000-0000-0000-000000000000", "score": 95, "title": "OK Computer OKNOTOK", "status": "Official"},
        {"id": RELEASE, "score": 100, "title": "OK Computer", "status": "Official"},
        {"id": "11111111-1111-1111-1111-111111111111", "score": 40, "title": "OK Computer", "status": "Bootleg"}
    ]}))
    .into_response()
}

async fn artist(Path(id): Path<String>) -> Response {
    if id != ARTIST {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "id": ARTIST, "name": "Radiohead",
        "genres": [{"name": "rock", "count": 9}],
        "relations": [{"url": {"resource": "https://www.discogs.com/artist/3840-Radiohead"}}]
    }))
    .into_response()
}

async fn caa(Path((kind, id)): Path<(String, String)>) -> Response {
    // The release itself has no art; its release group does.
    if kind == "release-group" && id == GROUP {
        return Json(json!({"images": [
            {"image": "http://coverartarchive.org/back.jpg", "front": false, "types": ["Back"]},
            {"image": "http://coverartarchive.org/front.jpg", "front": true, "types": ["Front"],
             "thumbnails": {"1200": "http://coverartarchive.org/front-1200.jpg"}}
        ]}))
        .into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn discogs_artist(Path(id): Path<u64>, headers: HeaderMap) -> Response {
    if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some("Discogs token=tok") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if id != 3840 {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "id": 3840, "name": "Radiohead",
        "profile": "English band formed by [a=Thom Yorke].",
        "images": [
            {"type": "secondary", "uri": "https://i.discogs.com/2.jpg"},
            {"type": "primary", "uri": "https://i.discogs.com/1.jpg", "width": 600, "height": 400}
        ]
    }))
    .into_response()
}

async fn serve(fake: Fake) -> SocketAddr {
    let app = Router::new()
        .route("/ws/2/release", get(release_search))
        .route("/ws/2/release/{id}", get(release))
        .route("/ws/2/artist/{id}", get(artist))
        .route("/caa/{kind}/{id}", get(caa))
        .route("/discogs/artists/{id}", get(discogs_artist))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

fn http() -> Http {
    Http::new().unwrap().without_rate_limits()
}

#[tokio::test]
async fn release_lookup_and_search() {
    let fake = Fake::default();
    let addr = serve(fake.clone()).await;
    let mb = MusicBrainz::new(http()).with_base(format!("http://{addr}/ws/2"));

    let found = mb
        .search_release("OK Computer", Some("Radiohead"))
        .await
        .unwrap();
    assert_eq!(found.as_deref(), Some(RELEASE));

    let album = mb.release(RELEASE).await.unwrap().unwrap();
    assert_eq!(album.release_group_id.as_deref(), Some(GROUP));
    assert_eq!(album.metadata.genres, vec!["Alternative Rock"]);
    assert!(
        mb.release("22222222-2222-2222-2222-222222222222")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn retries_when_busy() {
    let fake = Fake::default();
    fake.busy_left.store(2, Ordering::SeqCst);
    let addr = serve(fake.clone()).await;
    let mb = MusicBrainz::new(http()).with_base(format!("http://{addr}/ws/2"));
    assert!(mb.release(RELEASE).await.unwrap().is_some());
    assert_eq!(fake.calls.load(Ordering::SeqCst), 3);

    // More refusals than retries: an error, not a hang.
    fake.busy_left.store(10, Ordering::SeqCst);
    let err = mb.release(RELEASE).await.unwrap_err();
    assert!(err.to_string().contains("503"), "{err}");
}

#[tokio::test]
async fn artist_with_discogs_link_and_photos() {
    let addr = serve(Fake::default()).await;
    let mb = MusicBrainz::new(http()).with_base(format!("http://{addr}/ws/2"));
    let a = mb.artist(ARTIST).await.unwrap().unwrap();
    assert_eq!(a.discogs_id, Some(3840));

    let d = Discogs::new(http(), "tok").with_base(format!("http://{addr}/discogs"));
    let m = d.artist(3840).await.unwrap().unwrap();
    assert_eq!(
        m.overview.as_deref(),
        Some("English band formed by Thom Yorke.")
    );
    assert_eq!(m.images[0].image_type, "Primary");
    assert_eq!(m.images[0].url, "https://i.discogs.com/1.jpg");
    assert_eq!(m.images[1].image_type, "Backdrop");

    let bad = Discogs::new(http(), "wrong").with_base(format!("http://{addr}/discogs"));
    assert!(bad.artist(3840).await.unwrap_err().is_unauthorized());
}

#[tokio::test]
async fn cover_falls_back_to_release_group() {
    let addr = serve(Fake::default()).await;
    let caa = CoverArt::new(http()).with_base(format!("http://{addr}/caa"));
    let art = caa.album_art(Some(RELEASE), Some(GROUP)).await.unwrap();
    assert_eq!(art.len(), 1);
    assert_eq!(art[0].url, "https://coverartarchive.org/front-1200.jpg");
    assert!(caa.album_art(Some(RELEASE), None).await.unwrap().is_empty());
}
