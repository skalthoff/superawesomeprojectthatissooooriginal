//! The remote metadata pass against a fake TMDB: matching, fill-only
//! merging, locks, imported items, image downloads and rate-limit-friendly
//! request counts.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use jf_core::config::{Config, Secret};
use jf_core::item::ItemKind;
use jf_db::{Db, ItemQuery, RemoteMode};
use jf_media::Prober;
use jf_providers::Providers;
use jf_providers::http::Http;
use jf_service::Refresher;
use serde_json::json;

/// A 1x1 PNG.
const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x60, 0x00, 0x02, 0x00,
    0x00, 0x05, 0x00, 0x01, 0xE9, 0xFA, 0xDC, 0xD8, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44,
    0xAE, 0x42, 0x60, 0x82,
];

#[derive(Clone, Default)]
struct Fake {
    api_calls: Arc<AtomicUsize>,
    season_calls: Arc<AtomicUsize>,
    image_calls: Arc<AtomicUsize>,
    /// Answer every API call with 401.
    refuse: Arc<std::sync::atomic::AtomicBool>,
    /// Image downloads fail with 500.
    images_down: Arc<std::sync::atomic::AtomicBool>,
}

type Q = Query<std::collections::HashMap<String, String>>;

fn check(f: &Fake, q: &Q) -> Option<Response> {
    f.api_calls.fetch_add(1, Ordering::SeqCst);
    if f.refuse.load(Ordering::SeqCst) || q.get("api_key").map(String::as_str) != Some("test-key") {
        return Some(StatusCode::UNAUTHORIZED.into_response());
    }
    None
}

async fn search_movie(State(f): State<Fake>, q: Q) -> Response {
    if let Some(r) = check(&f, &q) {
        return r;
    }
    let results = match q.get("query").map(String::as_str) {
        Some("The Matrix") => json!([
            {"id": 604, "title": "The Matrix Reloaded", "release_date": "2003-05-15"},
            {"id": 603, "title": "The Matrix", "release_date": "1999-03-31"}
        ]),
        _ => json!([]),
    };
    Json(json!({ "results": results })).into_response()
}

async fn movie(State(f): State<Fake>, UrlPath(id): UrlPath<u64>, q: Q) -> Response {
    if let Some(r) = check(&f, &q) {
        return r;
    }
    if id != 603 {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "id": 603, "imdb_id": "tt0133093", "title": "The Matrix", "original_title": "The Matrix",
        "overview": "A hacker learns the truth.", "tagline": "Welcome to the Real World.",
        "release_date": "1999-03-31", "runtime": 136, "vote_average": 8.2, "vote_count": 25000,
        "genres": [{"name": "Action"}, {"name": "Science Fiction"}],
        "production_companies": [{"name": "Warner Bros. Pictures"}],
        "production_countries": [{"iso_3166_1": "US", "name": "United States of America"}],
        "credits": {
            "cast": [{"name": "Keanu Reeves", "character": "Neo", "order": 0, "profile_path": "/k.jpg"}],
            "crew": [{"name": "Lana Wachowski", "job": "Director", "department": "Directing"}]
        },
        "images": {
            "posters": [
                {"file_path": "/poster-de.png", "iso_639_1": "de", "vote_average": 9.0},
                {"file_path": "/poster-en.png", "iso_639_1": "en", "vote_average": 5.0}
            ],
            "backdrops": [
                {"file_path": "/bd1.png", "iso_639_1": null, "vote_average": 5.0},
                {"file_path": "/bd2.png", "iso_639_1": null, "vote_average": 6.0},
                {"file_path": "/missing.png", "iso_639_1": null, "vote_average": 1.0}
            ],
            "logos": []
        },
        "release_dates": {"results": [{"iso_3166_1": "US", "release_dates": [{"certification": "R", "type": 3}]}]}
    }))
    .into_response()
}

async fn movie_images(State(f): State<Fake>, UrlPath(id): UrlPath<u64>, q: Q) -> Response {
    if let Some(r) = check(&f, &q) {
        return r;
    }
    if id != 603 {
        return StatusCode::NOT_FOUND.into_response();
    }
    // Without include_image_language, every language.
    let all = !q.contains_key("include_image_language");
    let mut posters =
        vec![json!({"file_path": "/poster-en.png", "iso_639_1": "en", "vote_average": 5.0})];
    if all {
        posters
            .push(json!({"file_path": "/poster-de.png", "iso_639_1": "de", "vote_average": 9.0}));
    }
    Json(json!({
        "posters": posters,
        "backdrops": [{"file_path": "/bd1.png", "iso_639_1": null, "vote_average": 5.0, "width": 1920, "height": 1080}],
        "logos": []
    }))
    .into_response()
}

async fn collection(State(f): State<Fake>, UrlPath(id): UrlPath<u64>, q: Q) -> Response {
    if let Some(r) = check(&f, &q) {
        return r;
    }
    if id != 2344 {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "id": 2344, "name": "The Matrix Collection", "overview": "Three films.",
        "poster_path": "/coll.png"
    }))
    .into_response()
}

async fn search_tv(State(f): State<Fake>, q: Q) -> Response {
    if let Some(r) = check(&f, &q) {
        return r;
    }
    let results = match q.get("query").map(String::as_str) {
        Some("Severance") => {
            json!([{"id": 95396, "name": "Severance", "first_air_date": "2022-02-17"}])
        }
        _ => json!([]),
    };
    Json(json!({ "results": results })).into_response()
}

async fn tv(State(f): State<Fake>, UrlPath(id): UrlPath<u64>, q: Q) -> Response {
    if let Some(r) = check(&f, &q) {
        return r;
    }
    if id != 95396 {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "id": 95396, "name": "Severance", "overview": "Work-life balance, surgically.",
        "first_air_date": "2022-02-17", "status": "Returning Series",
        "genres": [{"name": "Drama"}], "networks": [{"name": "Apple TV+"}],
        "external_ids": {"imdb_id": "tt11280740", "tvdb_id": 371980},
        "content_ratings": {"results": [{"iso_3166_1": "US", "rating": "TV-MA"}]},
        "poster_path": "/sev.png"
    }))
    .into_response()
}

async fn season(State(f): State<Fake>, UrlPath((id, n)): UrlPath<(u64, i32)>, q: Q) -> Response {
    if let Some(r) = check(&f, &q) {
        return r;
    }
    f.season_calls.fetch_add(1, Ordering::SeqCst);
    if id != 95396 || n != 1 {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({
        "id": 1, "name": "Season 1", "season_number": 1, "air_date": "2022-02-17",
        "poster_path": "/s1.png",
        "episodes": [
            {"id": 11, "episode_number": 1, "name": "Good News About Hell", "air_date": "2022-02-17", "still_path": "/e1.png"},
            {"id": 12, "episode_number": 2, "name": "Half Loop", "air_date": "2022-02-18"}
        ]
    }))
    .into_response()
}

async fn image(State(f): State<Fake>, UrlPath(name): UrlPath<String>) -> Response {
    f.image_calls.fetch_add(1, Ordering::SeqCst);
    if f.images_down.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    if name == "missing.png" {
        return StatusCode::NOT_FOUND.into_response();
    }
    PNG.into_response()
}

async fn serve(fake: Fake) -> SocketAddr {
    let app = Router::new()
        .route("/3/search/movie", get(search_movie))
        .route("/3/movie/{id}", get(movie))
        .route("/3/movie/{id}/images", get(movie_images))
        .route("/3/collection/{id}", get(collection))
        .route("/3/search/tv", get(search_tv))
        .route("/3/tv/{id}", get(tv))
        .route("/3/tv/{id}/season/{n}", get(season))
        .route("/img/{name}", get(image))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

fn providers(addr: SocketAddr, image_dir: &Path) -> Providers {
    let mut config = Config::parse("").unwrap();
    config.metadata.tmdb_api_key = Some(Secret::new("test-key"));
    config.metadata.musicbrainz = false;
    config.metadata.image_dir = Some(image_dir.to_owned());
    config.metadata.max_backdrops = 2;
    let mut p = Providers::with_http(&config, Http::new().unwrap().without_rate_limits());
    p.tmdb = p
        .tmdb
        .map(|t| t.with_bases(format!("http://{addr}/3"), format!("http://{addr}/img")));
    p
}

fn write(root: &Path, rel: &str, body: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

async fn items(db: &Db, kind: ItemKind) -> Vec<jf_db::Item> {
    db.query_items(&ItemQuery {
        recursive: true,
        include_kinds: vec![kind],
        ..ItemQuery::default()
    })
    .await
    .unwrap()
    .0
}

struct Setup {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    images: std::path::PathBuf,
    db: Db,
    fake: Fake,
    addr: SocketAddr,
}

async fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("media");
    let images = dir.path().join("images");
    std::fs::create_dir_all(&root).unwrap();
    let fake = Fake::default();
    let addr = serve(fake.clone()).await;
    Setup {
        _dir: dir,
        root,
        images,
        db: Db::open_in_memory().await.unwrap(),
        fake,
        addr,
    }
}

impl Setup {
    async fn library(&self, kind: &str) -> jf_core::id::JfId {
        self.db
            .create_library(
                "Lib",
                Some(kind),
                &[self.root.to_str().unwrap().to_owned()],
                &json!({}),
            )
            .await
            .unwrap()
            .id
    }

    fn refresher(&self) -> Refresher {
        // A prober that never runs: stub files fail to probe, which is fine.
        Refresher::new(self.db.clone(), Prober::new("/nonexistent/ffprobe", 1))
            .with_providers(Some(providers(self.addr, &self.images)))
    }
}

#[tokio::test]
async fn new_movie_gets_tmdb_metadata_and_images_once() {
    let s = setup().await;
    write(&s.root, "The Matrix (1999)/The Matrix (1999).mkv", b"x");
    let lib = s.library("movies").await;
    let refresher = s.refresher();

    let report = refresher.refresh_library(lib).await.unwrap();
    assert_eq!(report.remote.updated, 1);

    let m = &items(&s.db, ItemKind::Movie).await[0];
    assert_eq!(m.name, "The Matrix");
    assert_eq!(m.overview.as_deref(), Some("A hacker learns the truth."));
    assert_eq!(m.official_rating.as_deref(), Some("R"));
    assert_eq!(m.community_rating, Some(8.2));
    assert_eq!(m.metadata["Genres"], json!(["Action", "Science Fiction"]));
    assert_eq!(m.metadata["People"][0]["Name"], "Keanu Reeves");
    assert_eq!(m.metadata["People"][1]["Type"], "Director");
    let ext = s.db.external_ids_for(&[m.id]).await.unwrap();
    assert_eq!(ext[&m.id]["Tmdb"], "603");
    assert_eq!(ext[&m.id]["Imdb"], "tt0133093");

    let imgs = s.db.item_images(m.id).await.unwrap();
    let kinds: Vec<_> = imgs.iter().map(|i| i.image_type.as_str()).collect();
    // The English poster (not the higher-voted German one), the two best
    // backdrops; the missing one is skipped.
    assert_eq!(kinds, ["Backdrop", "Backdrop", "Primary"]);
    assert!(imgs.iter().all(|i| i.source == "remote"));
    assert!(
        imgs.iter()
            .all(|i| Path::new(&i.path).starts_with(&s.images))
    );
    assert!(imgs.iter().all(|i| i.width == Some(1)));
    assert!(Path::new(&imgs[0].path).exists());

    // A rescan looks nothing up again.
    let calls = s.fake.api_calls.load(Ordering::SeqCst);
    let images = s.fake.image_calls.load(Ordering::SeqCst);
    let report = refresher.refresh_library(lib).await.unwrap();
    assert_eq!(report.remote.updated, 0);
    assert_eq!(s.fake.api_calls.load(Ordering::SeqCst), calls);
    assert_eq!(s.fake.image_calls.load(Ordering::SeqCst), images);
    // And the name survives the rescan.
    assert_eq!(items(&s.db, ItemKind::Movie).await[0].name, "The Matrix");
}

#[tokio::test]
async fn nfo_and_local_images_win_over_tmdb() {
    let s = setup().await;
    write(&s.root, "The Matrix (1999)/The Matrix (1999).mkv", b"x");
    write(
        &s.root,
        "The Matrix (1999)/movie.nfo",
        br#"<movie><title>The Matrix</title><sorttitle>Matrix 1</sorttitle><plot>My own plot.</plot></movie>"#,
    );
    write(&s.root, "The Matrix (1999)/poster.png", PNG);
    let lib = s.library("movies").await;
    s.refresher().refresh_library(lib).await.unwrap();

    let m = &items(&s.db, ItemKind::Movie).await[0];
    assert_eq!(m.forced_sort_name.as_deref(), Some("Matrix 1"));
    assert_eq!(m.overview.as_deref(), Some("My own plot."));
    // Empty fields are filled.
    assert_eq!(m.tagline.as_deref(), Some("Welcome to the Real World."));
    let imgs = s.db.item_images(m.id).await.unwrap();
    let primaries: Vec<_> = imgs.iter().filter(|i| i.image_type == "Primary").collect();
    assert_eq!(primaries.len(), 1);
    assert_eq!(primaries[0].source, "local");
}

#[tokio::test]
async fn locked_and_imported_items_are_not_looked_up() {
    let s = setup().await;
    write(&s.root, "The Matrix (1999)/The Matrix (1999).mkv", b"x");
    write(
        &s.root,
        "The Matrix (1999)/movie.nfo",
        br#"<movie><title>The Matrix</title><lockdata>true</lockdata></movie>"#,
    );
    write(&s.root, "Other (2001)/Other (2001).mkv", b"x");
    let lib = s.library("movies").await;

    // Scan without providers, then mark one movie as imported from Jellyfin.
    Refresher::new(s.db.clone(), Prober::new("/nonexistent/ffprobe", 1))
        .refresh_library(lib)
        .await
        .unwrap();
    let other = items(&s.db, ItemKind::Movie)
        .await
        .into_iter()
        .find(|m| m.name == "Other")
        .unwrap();
    s.db.mark_remote_imported(&[other.id]).await.unwrap();

    let report = s.refresher().refresh_library(lib).await.unwrap();
    assert_eq!(report.remote, jf_service::RemoteCounts::default());
    assert_eq!(s.fake.api_calls.load(Ordering::SeqCst), 0);

    // An explicit refresh of the imported item does look it up (and finds
    // nothing for "Other").
    let r = s
        .refresher()
        .refresh_item_remote(other.id, RemoteMode::FillMissing)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.not_found, 1);
}

#[tokio::test]
async fn series_seasons_and_episodes_cost_one_request_per_season() {
    let s = setup().await;
    write(&s.root, "Severance/Season 1/Severance S01E01.mkv", b"x");
    write(&s.root, "Severance/Season 1/Severance S01E02.mkv", b"x");
    write(&s.root, "Severance/Season 1/Severance S01E09.mkv", b"x");
    let lib = s.library("tvshows").await;
    let report = s.refresher().refresh_library(lib).await.unwrap();
    // Series, season and two episodes; episode 9 isn't on TMDB.
    assert_eq!(report.remote.updated, 4);
    assert_eq!(report.remote.not_found, 1);
    assert_eq!(s.fake.season_calls.load(Ordering::SeqCst), 1);

    let series = &items(&s.db, ItemKind::Series).await[0];
    assert_eq!(series.official_rating.as_deref(), Some("TV-MA"));
    assert_eq!(series.metadata["Status"], "Continuing");
    let ext = s.db.external_ids_for(&[series.id]).await.unwrap();
    assert_eq!(ext[&series.id]["Tvdb"], "371980");

    let mut eps = items(&s.db, ItemKind::Episode).await;
    eps.sort_by_key(|e| e.index_number);
    assert_eq!(eps[0].name, "Good News About Hell");
    assert_eq!(eps[1].name, "Half Loop");
    assert_eq!(eps[0].index_number, Some(1));
    let still = s.db.item_images(eps[0].id).await.unwrap();
    assert_eq!(still.len(), 1);
}

#[tokio::test]
async fn refused_key_keeps_items_for_the_next_pass() {
    let s = setup().await;
    write(&s.root, "The Matrix (1999)/The Matrix (1999).mkv", b"x");
    let lib = s.library("movies").await;
    s.fake.refuse.store(true, Ordering::SeqCst);
    let refresher = s.refresher();
    // The refresh itself still succeeds.
    let report = refresher.refresh_library(lib).await.unwrap();
    assert_eq!(report.remote.updated, 0);
    let m = &items(&s.db, ItemKind::Movie).await[0];
    assert_eq!(s.db.remote_status(m.id).await.unwrap(), None);

    s.fake.refuse.store(false, Ordering::SeqCst);
    let report = refresher.refresh_library(lib).await.unwrap();
    assert_eq!(report.remote.updated, 1);
}

#[tokio::test]
async fn replace_all_overwrites_unlocked_fields() {
    let s = setup().await;
    write(&s.root, "The Matrix (1999)/The Matrix (1999).mkv", b"x");
    write(
        &s.root,
        "The Matrix (1999)/movie.nfo",
        br#"<movie><title>The Matrix</title><plot>Old plot.</plot><tagline>Old tagline</tagline><uniqueid type="tmdb">603</uniqueid></movie>"#,
    );
    let lib = s.library("movies").await;
    let refresher = s.refresher();
    refresher.refresh_library(lib).await.unwrap();
    let m = &items(&s.db, ItemKind::Movie).await[0];
    assert_eq!(m.overview.as_deref(), Some("Old plot."));
    // The NFO's TMDB id skipped the search.
    assert_eq!(s.fake.api_calls.load(Ordering::SeqCst), 1);

    refresher
        .refresh_item_remote(m.id, RemoteMode::ReplaceAll)
        .await
        .unwrap();
    let m = &items(&s.db, ItemKind::Movie).await[0];
    assert_eq!(m.overview.as_deref(), Some("A hacker learns the truth."));
    assert_eq!(m.tagline.as_deref(), Some("Welcome to the Real World."));
}

#[tokio::test]
async fn items_wait_for_a_provider_to_be_configured() {
    let s = setup().await;
    write(&s.root, "The Matrix (1999)/The Matrix (1999).mkv", b"x");
    let lib = s.library("movies").await;
    let mut no_tmdb = providers(s.addr, &s.images);
    no_tmdb.tmdb = None;
    Refresher::new(s.db.clone(), Prober::new("/nonexistent/ffprobe", 1))
        .with_providers(Some(no_tmdb))
        .refresh_library(lib)
        .await
        .unwrap();
    let m = &items(&s.db, ItemKind::Movie).await[0];
    assert_eq!(s.db.remote_status(m.id).await.unwrap(), None);

    // Once a key is set, the existing movie is looked up.
    let report = s.refresher().refresh_library(lib).await.unwrap();
    assert_eq!(report.remote.updated, 1);
    assert_eq!(report.remote.updated_ids, vec![m.id]);
}

#[tokio::test]
async fn failed_artwork_is_retried() {
    let s = setup().await;
    write(&s.root, "The Matrix (1999)/The Matrix (1999).mkv", b"x");
    let lib = s.library("movies").await;
    s.fake.images_down.store(true, Ordering::SeqCst);
    let refresher = s.refresher();
    refresher.refresh_library(lib).await.unwrap();
    let m = &items(&s.db, ItemKind::Movie).await[0];
    assert_eq!(m.overview.as_deref(), Some("A hacker learns the truth."));
    assert!(s.db.item_images(m.id).await.unwrap().is_empty());
    assert_eq!(
        s.db.remote_status(m.id).await.unwrap().as_deref(),
        Some("error")
    );

    // Due again (as if six hours passed): the artwork comes through.
    s.db.set_remote_state(m.id, jf_db::RemoteStatus::Error, Some(chrono::Utc::now()))
        .await
        .unwrap();
    s.fake.images_down.store(false, Ordering::SeqCst);
    refresher.refresh_library(lib).await.unwrap();
    assert_eq!(s.db.item_images(m.id).await.unwrap().len(), 3);
    assert_eq!(
        s.db.remote_status(m.id).await.unwrap().as_deref(),
        Some("ok")
    );
}

#[tokio::test]
async fn identify_searches_and_applies_a_match() {
    let s = setup().await;
    write(&s.root, "Some Film (1999)/Some Film (1999).mkv", b"x");
    let lib = s.library("movies").await;
    let refresher = s.refresher();
    refresher.refresh_library(lib).await.unwrap();
    let m = items(&s.db, ItemKind::Movie).await.remove(0);
    assert_eq!(m.name, "Some Film");
    // Jellyfin's poster for it, which Identify should replace.
    s.db.replace_images(
        m.id,
        "imported",
        &[jf_db::ImageRecord {
            image_type: "Primary".into(),
            path: "/old/poster.jpg".into(),
            width: None,
            height: None,
            blurhash: None,
            modified_at: String::new(),
        }],
    )
    .await
    .unwrap();

    // Search by name: TMDB's hits in its order.
    let hits = refresher
        .remote_search(
            jf_service::SearchKind::Movie,
            &jf_service::SearchInfo {
                name: "The Matrix".into(),
                ..jf_service::SearchInfo::default()
            },
        )
        .await
        .unwrap();
    let names: Vec<_> = hits.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, ["The Matrix Reloaded", "The Matrix"]);
    assert_eq!(hits[1].provider_ids["Tmdb"], "603");
    assert_eq!(hits[1].production_year, Some(1999));
    // A known id finds exactly that movie.
    let exact = refresher
        .remote_search(
            jf_service::SearchKind::Movie,
            &jf_service::SearchInfo {
                name: "whatever".into(),
                provider_ids: [("Tmdb".to_owned(), "603".to_owned())].into(),
                ..jf_service::SearchInfo::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].provider_ids["Imdb"], "tt0133093");
    assert!(
        exact[0]
            .image_url
            .as_deref()
            .unwrap()
            .ends_with("/poster-en.png")
    );

    // Apply: new ids, metadata replaced, Jellyfin's poster swapped for TMDB's.
    let ids = [("Tmdb".to_owned(), "603".to_owned())].into();
    assert!(refresher.apply_identity(m.id, &ids, true).await.unwrap());
    let m = items(&s.db, ItemKind::Movie).await.remove(0);
    assert_eq!(m.name, "The Matrix");
    assert_eq!(m.overview.as_deref(), Some("A hacker learns the truth."));
    let ext = s.db.external_ids_for(&[m.id]).await.unwrap();
    assert_eq!(ext[&m.id]["Tmdb"], "603");
    let imgs = s.db.item_images(m.id).await.unwrap();
    let primary = imgs.iter().find(|i| i.image_type == "Primary").unwrap();
    assert_eq!(primary.source, "remote");
    assert!(imgs.iter().all(|i| i.path != "/old/poster.jpg"));

    // The image picker: the server's language unless asked for all.
    let list = refresher.remote_images(m.id, None, false).await.unwrap();
    let urls: Vec<_> = list
        .iter()
        .map(|i| (i.image.image_type, i.image.url.rsplit('/').next().unwrap()))
        .collect();
    assert_eq!(
        urls,
        [("Primary", "poster-en.png"), ("Backdrop", "bd1.png")]
    );
    assert!(list.iter().all(|i| i.provider == "TheMovieDb"));
    let all = refresher
        .remote_images(m.id, Some("Primary"), true)
        .await
        .unwrap();
    assert_eq!(all.len(), 2);

    // Picking one adds it as chosen by hand.
    let url = list[1].image.url.clone();
    assert!(
        refresher
            .download_image(m.id, "Backdrop", &url)
            .await
            .unwrap()
    );
    let imgs = s.db.item_images(m.id).await.unwrap();
    assert!(
        imgs.iter()
            .any(|i| i.image_type == "Backdrop" && i.source == "user")
    );
}

#[tokio::test]
async fn image_policy_skip_leaves_artwork_alone() {
    let s = setup().await;
    write(&s.root, "The Matrix (1999)/The Matrix (1999).mkv", b"x");
    let lib = s.library("movies").await;
    // Scan without lookups, then look up metadata only, as with
    // ImageRefreshMode=None.
    Refresher::new(s.db.clone(), Prober::new("/nonexistent/ffprobe", 1))
        .refresh_library(lib)
        .await
        .unwrap();
    let m = items(&s.db, ItemKind::Movie).await.remove(0);
    s.refresher()
        .refresh_items_remote_with(
            &[m.id],
            Some(RemoteMode::ReplaceAll),
            jf_service::ImagePolicy::Skip,
        )
        .await
        .unwrap();
    let m = items(&s.db, ItemKind::Movie).await.remove(0);
    assert_eq!(m.name, "The Matrix");
    assert!(s.db.item_images(m.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn artwork_only_refresh_writes_no_metadata() {
    let s = setup().await;
    write(&s.root, "The Matrix (1999)/The Matrix (1999).mkv", b"x");
    let lib = s.library("movies").await;
    Refresher::new(s.db.clone(), Prober::new("/nonexistent/ffprobe", 1))
        .refresh_library(lib)
        .await
        .unwrap();
    let m = items(&s.db, ItemKind::Movie).await.remove(0);
    s.refresher()
        .refresh_items_remote_with(&[m.id], None, jf_service::ImagePolicy::FillMissing)
        .await
        .unwrap();
    let m = items(&s.db, ItemKind::Movie).await.remove(0);
    assert_eq!(m.overview, None);
    let ext = s.db.external_ids_for(&[m.id]).await.unwrap();
    assert!(!ext.contains_key(&m.id));
    let imgs = s.db.item_images(m.id).await.unwrap();
    assert!(imgs.iter().any(|i| i.image_type == "Primary"));
}

#[tokio::test]
async fn identify_applies_to_a_collection() {
    let s = setup().await;
    write(&s.root, "The Matrix (1999)/The Matrix (1999).mkv", b"x");
    let lib = s.library("movies").await;
    let refresher = s.refresher();
    refresher.refresh_library(lib).await.unwrap();
    let movie = items(&s.db, ItemKind::Movie).await.remove(0);
    let coll = s.db.create_collection(None, "Matrix films").await.unwrap();
    s.db.add_to_collection(coll, &[movie.id]).await.unwrap();
    let ids = [("Tmdb".to_owned(), "2344".to_owned())].into();
    assert!(refresher.apply_identity(coll, &ids, true).await.unwrap());
    let c = s.db.item(coll).await.unwrap().unwrap();
    assert_eq!(c.name, "The Matrix Collection");
    assert_eq!(c.overview.as_deref(), Some("Three films."));
    let imgs = s.db.item_images(coll).await.unwrap();
    assert_eq!(imgs[0].image_type, "Primary");
}
