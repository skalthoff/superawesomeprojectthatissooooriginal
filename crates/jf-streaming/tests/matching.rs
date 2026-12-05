//! Match results are stored and reused; MusicBrainz ISRC lookups are
//! cached; manual picks stick.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use jf_core::config::StreamingConfig;
use jf_db::Db;
use jf_streaming::matcher::ExternalTrack;
use jf_streaming::{Provider, Streaming};
use serde_json::json;

#[tokio::test]
async fn misses_are_stored_and_isrc_lookups_cached() {
    let hits = Arc::new(AtomicUsize::new(0));
    let mb = Router::new()
        .route(
            "/isrc/{isrc}",
            get(
                |State(n): State<Arc<AtomicUsize>>, Path(isrc): Path<String>| async move {
                    n.fetch_add(1, Ordering::SeqCst);
                    if isrc == "USRC17607839" {
                        Ok(Json(json!({"recordings": [{"id": "rec-1"}]})))
                    } else {
                        Err(StatusCode::NOT_FOUND)
                    }
                },
            ),
        )
        .with_state(hits.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, mb).await.unwrap() });

    let db = Db::open_in_memory().await.unwrap();
    let s = Streaming::new(db.clone(), &StreamingConfig::default())
        .with_musicbrainz(Some(format!("http://{addr}")));
    let index = s.library_index().await.unwrap();
    let tracks = vec![
        ExternalTrack {
            id: "t1".into(),
            isrc: Some("USRC17607839".into()),
            title: "Song".into(),
            artists: vec!["A".into()],
            ..Default::default()
        },
        ExternalTrack {
            id: "t2".into(),
            isrc: Some("GBAAA0000001".into()),
            title: "Other".into(),
            artists: vec!["B".into()],
            ..Default::default()
        },
    ];
    let r = s
        .match_tracks(Provider::Spotify, &index, &tracks)
        .await
        .unwrap();
    assert_eq!(r, vec![None, None]);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(
        db.isrc_recordings("USRC17607839").await.unwrap(),
        Some(vec!["rec-1".to_owned()])
    );
    assert_eq!(
        db.isrc_recordings("GBAAA0000001").await.unwrap(),
        Some(vec![])
    );
    // Second run: cached lookups, misses listed.
    s.match_tracks(Provider::Spotify, &index, &tracks)
        .await
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let missing = db.unmatched_streaming_tracks("spotify").await.unwrap();
    assert_eq!(missing.len(), 2);

    // A manual "not in the library" pick sticks.
    s.set_match(Provider::Spotify, &tracks[0], None)
        .await
        .unwrap();
    s.match_tracks(Provider::Spotify, &index, &tracks)
        .await
        .unwrap();
    let m = db
        .streaming_matches("spotify", &["t1".to_owned()])
        .await
        .unwrap();
    assert!(m[0].manual);
}
