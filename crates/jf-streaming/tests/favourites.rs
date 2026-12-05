//! Two-way likes sync against a fake Spotify: first run copies both
//! ways, a later unfavourite here is unliked there.

use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::Uri;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Duration, Utc};
use jf_core::config::StreamingConfig;
use jf_core::media::MediaInfo;
use jf_db::{Db, StreamingAccount, TrackTagResult, TrackUpdate};
use jf_library::{CollectionType, Library, scan};
use jf_streaming::{Endpoints, Provider, Streaming};
use serde_json::{Value, json};

#[derive(Default)]
struct Fake {
    writes: Vec<String>,
}

fn sp_track(id: &str, name: &str, artist: &str, isrc: &str, secs: i64) -> Value {
    json!({"id": id, "name": name, "duration_ms": secs * 1000,
           "external_ids": {"isrc": isrc},
           "artists": [{"name": artist}], "album": {"name": "Album"}})
}

async fn fake_spotify(liked: Arc<Mutex<Vec<Value>>>, log: Arc<Mutex<Fake>>) -> String {
    #[derive(Clone)]
    struct S(Arc<Mutex<Vec<Value>>>, Arc<Mutex<Fake>>);
    let app = Router::new()
        .route(
            "/me/tracks",
            get(|State(S(l, _)): State<S>| async move {
                let items: Vec<Value> = l
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|t| json!({"track": t}))
                    .collect();
                Json(json!({"items": items, "next": null}))
            }),
        )
        .route(
            "/me/library",
            axum::routing::put(|State(S(_, f)): State<S>, uri: Uri| async move {
                f.lock()
                    .unwrap()
                    .writes
                    .push(format!("PUT {}", uri.query().unwrap_or("")));
                Json(json!(null))
            })
            .delete(|State(S(_, f)): State<S>, uri: Uri| async move {
                f.lock()
                    .unwrap()
                    .writes
                    .push(format!("DELETE {}", uri.query().unwrap_or("")));
                Json(json!(null))
            }),
        )
        .route(
            "/search",
            get(
                |Query(q): Query<std::collections::HashMap<String, String>>| async move {
                    let items = if q.get("q").map(String::as_str) == Some("track:Bravo artist:Band")
                    {
                        vec![sp_track("spB", "Bravo", "Band", "USAAA0000002", 200)]
                    } else {
                        vec![]
                    };
                    Json(json!({"tracks": {"items": items}}))
                },
            ),
        )
        .route(
            "/tracks/{id}",
            get(|| async { Json(json!({"album": {"id": "spAlbum", "name": "Album"}})) }),
        )
        .with_state(S(liked, log));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn likes_sync_both_ways() {
    // A music library with two tagged tracks.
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
    let targets = db.tag_targets(lib.id).await.unwrap();
    assert_eq!(targets.len(), 2);
    let mut ids = std::collections::HashMap::new();
    let batch: Vec<TrackTagResult> = targets
        .iter()
        .map(|t| {
            let (title, isrc) = if t.path.contains("Alpha") {
                ("Alpha", "USAAA0000001")
            } else {
                ("Bravo", "USAAA0000002")
            };
            ids.insert(title, t.id);
            TrackTagResult {
                id: t.id,
                read_at: t.file_modified_at.clone(),
                update: Some(TrackUpdate {
                    title: Some(title.into()),
                    album: Some("Album".into()),
                    artists: vec!["Band".into()],
                    album_artists: vec!["Band".into()],
                    provider_ids: if title == "Bravo" {
                        // Bravo's ISRC tag is missing; it is found by name.
                        vec![]
                    } else {
                        vec![("Isrc".into(), isrc.into())]
                    },
                    media: MediaInfo {
                        run_time_ticks: Some(200 * 10_000_000),
                        ..MediaInfo::default()
                    },
                    ..TrackUpdate::default()
                }),
            }
        })
        .collect();
    db.apply_track_tags(&batch).await.unwrap();
    let (alpha, bravo) = (ids["Alpha"], ids["Bravo"]);

    let user = db
        .create_user("s", None, &json!({}), &json!({}))
        .await
        .unwrap();
    db.set_favorite(user.id, bravo, true).await.unwrap();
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

    // Spotify likes Alpha (by ISRC) and something not in the library.
    let liked = Arc::new(Mutex::new(vec![
        sp_track("spA", "Alpha", "Band", "USAAA0000001", 200),
        sp_track("spX", "Elsewhere", "Nobody", "USZZZ0000009", 180),
    ]));
    let log = Arc::new(Mutex::new(Fake::default()));
    let base = fake_spotify(liked.clone(), log.clone()).await;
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
            authorize: format!("{base}/authorize"),
            token: format!("{base}/token"),
            api: base.clone(),
        },
    );

    let index = s.library_index().await.unwrap();
    let r = s
        .sync_favourites(user.id, Provider::Spotify, &index)
        .await
        .unwrap();
    assert_eq!(r.liked_here, 1, "{r:?}");
    assert_eq!(r.liked_there, 1, "{r:?}");
    assert_eq!(r.not_in_library, 1);
    let favs = db.favourite_audio(user.id).await.unwrap();
    assert!(favs.contains(&alpha) && favs.contains(&bravo));
    assert_eq!(
        log.lock().unwrap().writes,
        vec!["PUT uris=spotify%3Atrack%3AspB".to_owned()]
    );

    // Spotify now has Bravo too. Unfavourite Alpha here: it is unliked there.
    liked
        .lock()
        .unwrap()
        .push(sp_track("spB", "Bravo", "Band", "USAAA0000002", 200));
    db.set_favorite(user.id, alpha, false).await.unwrap();
    let r = s
        .sync_favourites(user.id, Provider::Spotify, &index)
        .await
        .unwrap();
    assert_eq!(r.unliked_there, 1, "{r:?}");
    assert_eq!(r.liked_here + r.liked_there + r.unliked_here, 0, "{r:?}");
    assert_eq!(
        log.lock().unwrap().writes.last().unwrap(),
        "DELETE uris=spotify%3Atrack%3AspA"
    );

    // Share links: a track from its stored match, its album through the
    // track's album on Spotify. No search links.
    let alpha_item = db.item(alpha).await.unwrap().unwrap();
    let links = s.share_links(user.id, &alpha_item, &index).await.unwrap();
    assert_eq!(
        links,
        json!({"spotify": "https://open.spotify.com/track/spA"})
    );
    let album = db
        .item(alpha_item.album_id.expect("album"))
        .await
        .unwrap()
        .unwrap();
    let links = s.share_links(user.id, &album, &index).await.unwrap();
    assert_eq!(
        links,
        json!({"spotify": "https://open.spotify.com/album/spAlbum"})
    );

    // Signing in again to the same account keeps the agreed likes; a
    // different account starts afresh, so nothing reads as an unlike.
    let account = |ext: Option<&str>| StreamingAccount {
        user_id: user.id,
        provider: "spotify".into(),
        external_id: ext.map(str::to_owned),
        display_name: None,
        access_token: "tok".into(),
        refresh_token: None,
        expires_at: Utc::now() + Duration::hours(1),
        scopes: String::new(),
        linked_at: Utc::now(),
    };
    db.save_streaming_account(&account(None)).await.unwrap();
    assert!(
        !db.favourite_snapshot(user.id, "spotify")
            .await
            .unwrap()
            .is_empty()
    );
    db.save_streaming_account(&account(Some("someone-else")))
        .await
        .unwrap();
    assert!(
        db.favourite_snapshot(user.id, "spotify")
            .await
            .unwrap()
            .is_empty()
    );
}
