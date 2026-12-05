//! Resolving Spotify links with the server's app token: a track and an
//! album's tracks found in the library; someone else's playlist explained.

use axum::routing::{get, post};
use axum::{Json, Router};
use jf_core::config::{Secret, StreamingConfig};
use jf_core::media::MediaInfo;
use jf_db::{Db, TrackTagResult, TrackUpdate};
use jf_library::{CollectionType, Library, scan};
use jf_streaming::resolve::{Kind, parse_link};
use jf_streaming::{Endpoints, Provider, Streaming};
use serde_json::{Value, json};

fn t(id: &str, name: &str, secs: i64) -> Value {
    json!({"id": id, "name": name, "duration_ms": secs * 1000,
           "artists": [{"name": "Band"}], "album": {"name": "Album", "images": []}})
}

#[tokio::test]
async fn resolves_tracks_albums_and_playlists() {
    let dir = tempfile::tempdir().unwrap();
    for f in ["Band/Album/01 Alpha.flac", "Band/Album/02 Bravo.flac"] {
        let p = dir.path().join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }
    let root = dir.path().to_str().unwrap().to_owned();
    let db = Db::open_in_memory().await.unwrap();
    let lib = db
        .create_library(
            "Music",
            Some("music"),
            std::slice::from_ref(&root),
            &json!({}),
        )
        .await
        .unwrap();
    let l = Library {
        id: lib.id,
        collection_type: CollectionType::Music,
        paths: vec![root],
    };
    db.apply_scan(lib.id, &scan(&l).unwrap()).await.unwrap();
    let batch: Vec<TrackTagResult> = db
        .tag_targets(lib.id)
        .await
        .unwrap()
        .iter()
        .map(|x| TrackTagResult {
            id: x.id,
            read_at: x.file_modified_at.clone(),
            update: Some(TrackUpdate {
                title: Some(
                    if x.path.contains("Alpha") {
                        "Alpha"
                    } else {
                        "Bravo"
                    }
                    .into(),
                ),
                album: Some("Album".into()),
                artists: vec!["Band".into()],
                media: MediaInfo {
                    run_time_ticks: Some(200 * 10_000_000),
                    ..MediaInfo::default()
                },
                ..TrackUpdate::default()
            }),
        })
        .collect();
    db.apply_track_tags(&batch).await.unwrap();

    let app = Router::new()
        .route(
            "/token",
            post(|body: String| async move {
                assert!(body.contains("grant_type=client_credentials"));
                Json(json!({"access_token": "app", "expires_in": 3600}))
            }),
        )
        .route("/tracks/T1", get(|| async { Json(t("T1", "Alpha (Remastered 2020)", 201)) }))
        .route(
            "/albums/AL",
            get(|| async {
                Json(json!({"name": "Album", "artists": [{"name": "Band"}], "images": [],
                    "external_ids": {"upc": "000"},
                    "tracks": {"items": [t("T1", "Alpha", 200), t("T2", "Bravo", 200), t("T3", "Charlie", 200)]}}))
            }),
        )
        .route(
            "/playlists/PL",
            get(|| async {
                Json(json!({"name": "Mix", "owner": {"display_name": "friend"}, "images": []}))
            }),
        );
    let lst = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = lst.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(lst, app).await.unwrap() });
    let base = format!("http://{addr}");
    let s = Streaming::new(
        db.clone(),
        &StreamingConfig {
            spotify_client_id: Some("cid".into()),
            spotify_client_secret: Some(Secret::new("sec")),
            ..Default::default()
        },
    )
    .with_musicbrainz(None)
    .with_endpoints(
        Provider::Spotify,
        Endpoints {
            authorize: String::new(),
            token: format!("{base}/token"),
            api: base,
        },
    );
    let index = s.library_index().await.unwrap();

    let r = s
        .resolve(
            &parse_link("https://open.spotify.com/track/T1").unwrap(),
            None,
            &index,
        )
        .await
        .unwrap();
    assert_eq!(r.kind, Kind::Track);
    assert!(r.item_id.is_some(), "{r:?}");

    let r = s
        .resolve(&parse_link("spotify:album:AL").unwrap(), None, &index)
        .await
        .unwrap();
    let have: Vec<bool> = r.tracks.iter().map(|t| t.item_id.is_some()).collect();
    assert_eq!(have, [true, true, false]);

    let r = s
        .resolve(
            &parse_link("https://open.spotify.com/playlist/PL").unwrap(),
            None,
            &index,
        )
        .await
        .unwrap();
    assert_eq!(r.title, "Mix");
    assert!(r.tracks.is_empty());
    assert!(r.note.unwrap().contains("owner"));
}
