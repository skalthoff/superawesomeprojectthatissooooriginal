//! Taste signals from a fake Spotify: every list is stored with its kind
//! and rank; a refused source is skipped.

use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Duration, Utc};
use jf_core::config::StreamingConfig;
use jf_db::{Db, StreamingAccount};
use jf_streaming::{Endpoints, Provider, Streaming, taste};
use serde_json::{Value, json};

fn t(id: &str) -> Value {
    json!({"id": id, "name": format!("Song {id}"), "duration_ms": 1000,
           "artists": [{"name": "Band"}], "album": {"name": "A"}})
}

#[tokio::test]
async fn spotify_taste_is_stored() {
    let app = Router::new()
        .route(
            "/me/top/tracks",
            get(|| async { Json(json!({"items": [t("t1"), t("t2")]})) }),
        )
        .route(
            "/me/top/artists",
            get(|| async { Json(json!({"items": [{"id": "a1", "name": "Band"}]})) }),
        )
        .route(
            "/me/player/recently-played",
            get(|| async {
                Json(json!({"items": [{"track": t("t3"), "played_at": "2026-12-05T10:00:00Z"}]}))
            }),
        )
        // Followed artists refused in development mode.
        .route("/me/following", get(|| async { StatusCode::FORBIDDEN }))
        .route(
            "/me/tracks",
            get(|| async { Json(json!({"items": [{"track": t("t1")}], "next": null})) }),
        );
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });

    let db = Db::open_in_memory().await.unwrap();
    let user = db
        .create_user("s", None, &json!({}), &json!({}))
        .await
        .unwrap();
    db.save_streaming_account(&StreamingAccount {
        user_id: user.id,
        provider: "spotify".into(),
        external_id: None,
        display_name: None,
        access_token: "tok".into(),
        refresh_token: None,
        expires_at: Utc::now() + Duration::hours(1),
        scopes: String::new(),
        linked_at: Utc::now(),
    })
    .await
    .unwrap();
    let s = Streaming::new(
        db.clone(),
        &StreamingConfig {
            spotify_client_id: Some("cid".into()),
            ..Default::default()
        },
    )
    .with_musicbrainz(None)
    .with_endpoints(
        Provider::Spotify,
        Endpoints {
            authorize: String::new(),
            token: String::new(),
            api: format!("http://{addr}"),
        },
    );
    let index = s.library_index().await.unwrap();
    let n = s
        .refresh_taste(user.id, Provider::Spotify, &index)
        .await
        .unwrap();
    // 3 terms x (2 tracks + 1 artist) + 1 recent + 1 saved.
    assert_eq!(n, 11);
    let sig = taste::signals(&db, user.id).await.unwrap();
    let kinds: Vec<&str> = sig.iter().map(|s| s.kind.as_str()).collect();
    assert!(kinds.contains(&"top_tracks_short") && kinds.contains(&"top_artists_long"));
    assert!(!kinds.contains(&"followed_artist"));
    let recent = sig.iter().find(|s| s.kind == "recent").unwrap();
    assert_eq!(recent.external_id, "t3");
    assert!(recent.at.is_some());
    let second = sig
        .iter()
        .find(|s| s.kind == "top_tracks_medium" && s.rank == 1)
        .unwrap();
    assert_eq!(second.external_id, "t2");
    assert!(sig.iter().all(|s| s.item_id.is_none()));
    assert!(
        db.taste_refreshed_at(user.id, "spotify")
            .await
            .unwrap()
            .is_some()
    );
}
