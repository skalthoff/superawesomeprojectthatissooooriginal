//! Linking against a fake service: sign-in URL, code exchange, profile,
//! refresh on expiry.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use jf_core::config::{Secret, StreamingConfig};
use jf_db::Db;
use jf_streaming::{Endpoints, Provider, Streaming, StreamingError};
use serde_json::json;

async fn fake_service() -> (String, Arc<AtomicUsize>) {
    let refreshes = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/token",
            post(
                |State(n): State<Arc<AtomicUsize>>, body: String| async move {
                    if body.contains("grant_type=refresh_token") {
                        n.fetch_add(1, Ordering::SeqCst);
                        assert!(body.contains("refresh_token=r1"));
                        return Json(json!({"access_token": "a2", "expires_in": 3600}));
                    }
                    assert!(body.contains("grant_type=authorization_code"));
                    assert!(body.contains("code=the-code"));
                    assert!(body.contains("code_verifier="));
                    Json(json!({
                        "access_token": "a1", "refresh_token": "r1",
                        "expires_in": 3600, "scope": "user-library-read"
                    }))
                },
            ),
        )
        .route(
            "/api/me",
            get(|| async { Json(json!({"id": "spot123", "display_name": "S"})) }),
        )
        .with_state(refreshes.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}"), refreshes)
}

fn query(url: &str, key: &str) -> String {
    url.split(['?', '&'])
        .find_map(|kv| kv.strip_prefix(&format!("{key}=")))
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn link_exchange_and_refresh() {
    let (base, refreshes) = fake_service().await;
    let db = Db::open_in_memory().await.unwrap();
    let user = db
        .create_user("s", None, &json!({}), &json!({}))
        .await
        .unwrap();
    let cfg = StreamingConfig {
        public_url: Some("https://jf.example.com/".into()),
        spotify_client_id: Some("cid".into()),
        spotify_client_secret: Some(Secret::new("sec")),
        ..Default::default()
    };
    let s = Streaming::new(db.clone(), &cfg).with_endpoints(
        Provider::Spotify,
        Endpoints {
            authorize: format!("{base}/authorize"),
            token: format!("{base}/token"),
            api: format!("{base}/api"),
        },
    );
    assert!(s.configured(Provider::Spotify));
    assert!(!s.configured(Provider::Tidal));
    let redirect = s.redirect_uri(Provider::Spotify, "http://ignored");
    assert_eq!(
        redirect,
        "https://jf.example.com/streaming/callback/spotify"
    );

    let url = s
        .begin_link(user.id, Provider::Spotify, &redirect)
        .await
        .unwrap();
    assert!(url.starts_with(&format!("{base}/authorize?")));
    assert_eq!(query(&url, "client_id"), "cid");
    assert_eq!(query(&url, "code_challenge_method"), "S256");
    let state = query(&url, "state");

    // The wrong service can't finish someone else's sign-in.
    assert!(matches!(
        s.finish_link(Provider::Tidal, "the-code", &state).await,
        Err(StreamingError::NotConfigured(Provider::Tidal))
    ));
    let a = s
        .finish_link(Provider::Spotify, "the-code", &state)
        .await
        .unwrap();
    assert_eq!(a.external_id.as_deref(), Some("spot123"));
    assert_eq!(a.display_name.as_deref(), Some("S"));
    // State is single-use.
    assert!(matches!(
        s.finish_link(Provider::Spotify, "the-code", &state).await,
        Err(StreamingError::BadState)
    ));

    assert_eq!(
        s.access_token(user.id, Provider::Spotify).await.unwrap(),
        "a1"
    );
    db.update_streaming_tokens(
        user.id,
        "spotify",
        "a1",
        None,
        Utc::now() + Duration::seconds(10),
    )
    .await
    .unwrap();
    assert_eq!(
        s.access_token(user.id, Provider::Spotify).await.unwrap(),
        "a2"
    );
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);

    let me = s
        .api(
            user.id,
            Provider::Spotify,
            reqwest::Method::GET,
            "/me",
            None,
        )
        .await
        .unwrap();
    assert_eq!(me["id"], "spot123");
    assert!(s.unlink(user.id, Provider::Spotify).await.unwrap());
}
