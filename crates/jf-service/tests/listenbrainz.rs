//! The ListenBrainz refresh against a fake ListenBrainz: what it asks,
//! what it stores, and that it doesn't ask again for two weeks.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use jf_core::id::JfId;
use jf_db::{Db, LbKind, NewPlaylist};
use jf_providers::http::Http;
use jf_providers::listenbrainz::ListenBrainz;
use serde_json::{Value, json};

const A: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const B: &str = "8f6bd1e4-fbe1-4f50-aa9b-94c450ec0f11";
const C: &str = "cc197bad-dc9c-440d-a5b5-d52ba2e14234";
const REC: &str = "e5fd5d7d-7a0a-4a1b-9c1e-2b0a5d1f3c11";

#[derive(Clone, Default)]
struct Calls(Arc<AtomicUsize>);

async fn similar(
    State(c): State<Calls>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Json<Value> {
    c.0.fetch_add(1, Ordering::SeqCst);
    assert!(q.contains_key("algorithm"));
    let rows = match q["artist_mbids"].as_str() {
        A => json!([
            {"artist_mbid": B, "name": "B", "score": 300, "reference_mbid": A},
            {"artist_mbid": C, "name": "C", "score": 150, "reference_mbid": A}
        ]),
        _ => json!([]),
    };
    Json(rows)
}

async fn artist_pop(State(c): State<Calls>, Json(body): Json<Value>) -> Json<Value> {
    c.0.fetch_add(1, Ordering::SeqCst);
    let ids = body["artist_mbids"].as_array().unwrap();
    Json(Value::Array(
        ids.iter()
            .map(|m| json!({"artist_mbid": m, "total_listen_count": 1000, "total_user_count": 40}))
            .collect(),
    ))
}

async fn recording_pop(State(c): State<Calls>, Json(body): Json<Value>) -> Json<Value> {
    c.0.fetch_add(1, Ordering::SeqCst);
    let ids = body["recording_mbids"].as_array().unwrap();
    Json(Value::Array(
        ids.iter()
            .map(|m| {
                json!({"recording_mbid": m, "total_listen_count": null, "total_user_count": null})
            })
            .chain([json!({"recording_mbid": REC, "total_listen_count": 9, "total_user_count": 3})])
            .collect(),
    ))
}

async fn tagged(db: &Db, name: &str, ids: &[(&str, &str)]) {
    // Any item will do to carry tags; a playlist is the simplest to make.
    let id = JfId::new_random();
    db.create_playlist_with_id(&NewPlaylist {
        id,
        name: name.into(),
        ..NewPlaylist::default()
    })
    .await
    .unwrap();
    let ids: BTreeMap<String, String> = ids
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    db.set_provider_ids(id, &ids).await.unwrap();
}

#[tokio::test]
async fn refresh_fills_the_cache_and_waits_two_weeks() {
    let calls = Calls::default();
    let app = Router::new()
        .route("/similar-artists/json", get(similar))
        .route("/1/popularity/artist", post(artist_pop))
        .route("/1/popularity/recording", post(recording_pop))
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let lb = ListenBrainz::new(Http::new().unwrap().without_rate_limits())
        .with_bases(Some(&base), Some(&base));

    let db = Db::open_in_memory().await.unwrap();
    // Two artists joined in one tag, as Jellyfin stores them; upper case
    // as some taggers write them.
    tagged(
        &db,
        "track",
        &[
            ("MusicBrainzArtist", &format!("{}/{B}", A.to_uppercase())),
            ("MusicBrainzRecording", REC),
        ],
    )
    .await;

    let r = jf_service::refresh_listenbrainz(&db, &lb, 100, || false)
        .await
        .unwrap();
    assert_eq!(
        (r.similar, r.artists, r.recordings, r.failed, r.left),
        (2, 2, 1, 0, 0),
        "{r:?}"
    );
    let mut sim = db.rec_lb_similar().await.unwrap();
    sim.sort_by(|x, y| x.1.cmp(&y.1));
    assert_eq!(
        sim,
        vec![
            (A.to_owned(), B.to_owned(), 1.0),
            (A.to_owned(), C.to_owned(), 0.5),
        ]
    );
    assert_eq!(db.rec_lb_listeners(LbKind::Artist).await.unwrap().len(), 2);
    assert_eq!(
        db.rec_lb_listeners(LbKind::Recording).await.unwrap(),
        vec![(REC.to_owned(), 3)]
    );

    // Nothing is due again for two weeks.
    let before = calls.0.load(Ordering::SeqCst);
    let r = jf_service::refresh_listenbrainz(&db, &lb, 100, || false)
        .await
        .unwrap();
    assert_eq!((r.similar, r.artists, r.recordings), (0, 0, 0));
    assert_eq!(calls.0.load(Ordering::SeqCst), before);
}
