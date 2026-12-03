//! Recommendation routes, end to end: scan a movie library with NFO
//! metadata, watch something, then ask for similar items, suggestions,
//! recommendation rows and mixes the way clients do.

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

fn movie(root: &std::path::Path, title: &str, year: u32, genres: &[&str], director: &str) {
    let dir = root.join(format!("{title} ({year})"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{title} ({year}).mkv")), b"x").unwrap();
    let genres: String = genres
        .iter()
        .map(|g| format!("<genre>{g}</genre>"))
        .collect();
    std::fs::write(
        dir.join("movie.nfo"),
        format!(
            "<movie><title>{title}</title><year>{year}</year>{genres}\
             <director>{director}</director><runtime>100</runtime></movie>"
        ),
    )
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
async fn similar_suggestions_rows_and_mixes() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    movie(
        m,
        "Arrival",
        2016,
        &["Science Fiction", "Drama"],
        "Denis Villeneuve",
    );
    movie(
        m,
        "Dune",
        2021,
        &["Science Fiction", "Adventure"],
        "Denis Villeneuve",
    );
    movie(
        m,
        "Contact",
        1997,
        &["Science Fiction", "Drama"],
        "Robert Zemeckis",
    );
    movie(
        m,
        "Notting Hill",
        1999,
        &["Romance", "Comedy"],
        "Roger Michell",
    );
    movie(
        m,
        "Love Actually",
        2003,
        &["Romance", "Comedy"],
        "Richard Curtis",
    );

    let h = Harness::new().await;
    let (st, _) = h
        .call(
            "POST",
            &format!(
                "/Library/VirtualFolders?collectionType=movies&name=Movies&paths={}",
                m.to_string_lossy().replace('/', "%2F")
            ),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let folders = h.get("/Library/VirtualFolders").await;
    let lib = folders[0]["ItemId"].as_str().unwrap().to_owned();
    h.state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let all = h
        .get(&format!(
            "/Items?userId={}&Recursive=true&IncludeItemTypes=Movie",
            h.user
        ))
        .await;
    let id_of = |name: &str| -> String {
        all["Items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["Name"] == name)
            .unwrap()["Id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let arrival = id_of("Arrival");

    // Watch Arrival to the end, as a client reports it.
    let report = json!({"ItemId": arrival, "PlaySessionId": "p1", "PositionTicks": 0});
    let (st, _) = h.call("POST", "/Sessions/Playing", Some(report)).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let report = json!({"ItemId": arrival, "PlaySessionId": "p1", "PositionTicks": 100i64 * 60 * 10_000_000});
    let (st, _) = h
        .call("POST", "/Sessions/Playing/Stopped", Some(report))
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert!(h.state.recommender.refresh().await.unwrap());
    assert!(
        !h.state.recommender.refresh().await.unwrap(),
        "nothing changed"
    );

    let sim = h
        .get(&format!(
            "/Items/{arrival}/Similar?userId={}&limit=2&fields=PrimaryImageAspectRatio",
            h.user
        ))
        .await;
    assert_eq!(names(&sim)[0], "Dune", "{sim}");
    assert_eq!(sim["Items"][0]["Type"], "Movie");
    // Jellyfin Web asks with mixed case.
    let sim2 = h.get(&format!("/Movies/{arrival}/Similar?Limit=2")).await;
    assert_eq!(names(&sim2), names(&sim));

    let sugg = h
        .get(&format!(
            "/Items/Suggestions?userId={}&type=Movie&limit=10",
            h.user
        ))
        .await;
    let s = names(&sugg);
    assert!(!s.contains(&"Arrival".to_owned()), "{s:?}");
    assert_eq!(s[0], "Dune", "{s:?}");
    let page = h
        .get(&format!(
            "/Items/Suggestions?userId={}&type=Movie&limit=1",
            h.user
        ))
        .await;
    assert_eq!(page["Items"].as_array().unwrap().len(), 1);
    assert_eq!(
        page["TotalRecordCount"], 4,
        "every unwatched movie is eligible"
    );

    let rows = h
        .get(&format!(
            "/Movies/Recommendations?userId={}&categoryLimit=6&ItemLimit=8&ParentId={lib}",
            h.user
        ))
        .await;
    let rows = rows.as_array().unwrap();
    assert_eq!(rows[0]["RecommendationType"], "SimilarToRecentlyPlayed");
    assert_eq!(rows[0]["BaselineItemName"], "Arrival");
    assert_eq!(rows[0]["CategoryId"], arrival);
    assert!(rows.iter().any(
        |r| r["RecommendationType"] == "HasDirectorFromRecentlyPlayed"
            && r["BaselineItemName"] == "Denis Villeneuve"
            && names(r) == ["Dune"]
    ));

    // Mixes of things that aren't music are empty, not errors.
    let mix = h
        .get(&format!("/Items/{arrival}/InstantMix?userId={}", h.user))
        .await;
    assert_eq!(mix["Items"], json!([]));
    let mix = h.get("/MusicGenres/Jazz/InstantMix").await;
    assert_eq!(mix["TotalRecordCount"], 0);
    let (st, _) = h
        .call(
            "GET",
            "/Items/00000000000000000000000000000001/Similar",
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}
