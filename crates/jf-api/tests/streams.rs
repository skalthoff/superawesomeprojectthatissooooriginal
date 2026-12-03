//! Streamed bodies end cleanly, compressed or not.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::Config;
use jf_db::{Db, NewSession};
use serde_json::json;
use tower::ServiceExt;

#[tokio::test]
async fn bitrate_test_streams_to_the_end_when_compressed() {
    let db = Db::open_in_memory().await.unwrap();
    let user = db
        .create_user("a", None, &json!({"IsAdministrator": true}), &json!({}))
        .await
        .unwrap();
    db.create_session(
        "tok",
        &NewSession {
            user_id: user.id,
            device_id: "d",
            device_name: "Firefox",
            client: "Jellyfin Web",
            app_version: "10.11.0",
        },
    )
    .await
    .unwrap();
    let svc = service(app(AppState::new(db, Config::default()).await.unwrap()));
    for encoding in ["gzip", "br", "identity"] {
        let req = Request::builder()
            .uri("/Playback/BitrateTest?Size=500000")
            .header(header::AUTHORIZATION, r#"MediaBrowser Client="Jellyfin Web", Device="Firefox", DeviceId="d", Version="10.11.0", Token="tok""#)
            .header(header::ACCEPT_ENCODING, encoding)
            .body(Body::empty())
            .unwrap();
        let resp = svc.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        // Sent as is, whatever the client accepts.
        assert_eq!(body.len(), 500_000, "{encoding}");
    }
}
