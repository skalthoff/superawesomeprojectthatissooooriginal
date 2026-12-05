//! Spotify and Tidal account linking: the page, per-user status, the
//! sign-in redirect and callback outcomes, the admin status.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::{Config, StreamingConfig};
use jf_db::{Db, NewSession};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn call(
    svc: &jf_api::Service,
    token: Option<&str>,
    method: &str,
    uri: &str,
) -> (StatusCode, Vec<(String, String)>, Vec<u8>) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "jf.local:8096");
    if let Some(t) = token {
        req = req.header("X-Emby-Token", t);
    }
    let resp = svc
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let st = resp.status();
    let headers = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_owned()))
        .collect();
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (st, headers, body)
}

fn json_of(b: &[u8]) -> Value {
    serde_json::from_slice(b).unwrap()
}

fn location(h: &[(String, String)]) -> String {
    h.iter().find(|(k, _)| k == "location").unwrap().1.clone()
}

#[tokio::test]
async fn link_flow_and_status() {
    let db = Db::open_in_memory().await.unwrap();
    let admin = db
        .create_user("s", None, &json!({"IsAdministrator": true}), &json!({}))
        .await
        .unwrap();
    let bo = db
        .create_user("bo", None, &json!({}), &json!({}))
        .await
        .unwrap();
    for (tok, u) in [("adm", admin.id), ("bo", bo.id)] {
        db.create_session(
            tok,
            &NewSession {
                user_id: u,
                device_id: tok,
                device_name: "Firefox",
                client: "Jellyfin Web",
                app_version: "10.11.0",
            },
        )
        .await
        .unwrap();
    }
    let cache = tempfile::tempdir().unwrap();
    let state = AppState::new(
        db,
        Config {
            cache_dir: cache.path().to_owned(),
            streaming: StreamingConfig {
                spotify_client_id: Some("cid".into()),
                ..Default::default()
            },
            ..Config::default()
        },
    )
    .await
    .unwrap();
    let svc = service(app(state));

    // The page is public; its data is not.
    let (st, h, body) = call(&svc, None, "GET", "/streaming/accounts").await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        h.iter()
            .any(|(k, v)| k == "content-type" && v.starts_with("text/html"))
    );
    assert!(
        String::from_utf8(body)
            .unwrap()
            .contains("Spotify and Tidal")
    );
    let (st, _, _) = call(&svc, None, "GET", "/streaming/providers").await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _, body) = call(&svc, Some("bo"), "GET", "/Streaming/Providers").await;
    assert_eq!(st, StatusCode::OK);
    let list = json_of(&body);
    assert_eq!(list[0]["Id"], "spotify");
    assert_eq!(list[0]["Configured"], true);
    assert_eq!(list[0]["Linked"], false);
    assert_eq!(list[1]["Id"], "tidal");
    assert_eq!(list[1]["Configured"], false);

    // Linking hands back Spotify's sign-in page, with a redirect URL on
    // the address the request came in on.
    let (st, _, body) = call(&svc, Some("bo"), "POST", "/streaming/spotify/link").await;
    assert_eq!(st, StatusCode::OK);
    let url = json_of(&body)["Url"].as_str().unwrap().to_owned();
    assert!(url.starts_with("https://accounts.spotify.com/authorize?"));
    assert!(
        url.contains("redirect_uri=http%3A%2F%2Fjf.local%3A8096%2Fstreaming%2Fcallback%2Fspotify")
    );
    let (st, _, _) = call(&svc, Some("bo"), "POST", "/streaming/tidal/link").await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = call(&svc, Some("bo"), "POST", "/streaming/napster/link").await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Callbacks always land back on the page with the outcome.
    let (st, h, _) = call(
        &svc,
        None,
        "GET",
        "/streaming/callback/spotify?error=access_denied&state=x",
    )
    .await;
    assert!(st.is_redirection());
    assert_eq!(location(&h), "../accounts?error=declined&service=spotify");
    let (_, h, _) = call(
        &svc,
        None,
        "GET",
        "/streaming/callback/spotify?code=c&state=forged",
    )
    .await;
    assert_eq!(location(&h), "../accounts?error=expired&service=spotify");

    // Admin status: only for admins.
    let (st, _, _) = call(&svc, Some("bo"), "GET", "/streaming/status").await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, body) = call(&svc, Some("adm"), "GET", "/Streaming/Status").await;
    assert_eq!(st, StatusCode::OK);
    let s = json_of(&body);
    assert_eq!(s["PublicUrlSet"], false);
    assert_eq!(
        s["Providers"][0]["RedirectUri"],
        "http://jf.local:8096/streaming/callback/spotify"
    );
    assert_eq!(s["Providers"][0]["LinkedUsers"], 0);

    // The link page is public; resolving needs a user and a real link.
    let (st, _, body) = call(
        &svc,
        None,
        "GET",
        "/link/spotify/track/4uLU6hMCjMI75M1A2tKUQC",
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        String::from_utf8(body)
            .unwrap()
            .contains("Spotify or Tidal link")
    );
    let (st, _, _) = call(&svc, None, "GET", "/streaming/resolve?url=spotify:track:x").await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = call(
        &svc,
        Some("bo"),
        "GET",
        "/streaming/resolve?url=https%3A%2F%2Fexample.com%2Fx",
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // No app secret and bo hasn't linked Spotify: nothing to read with.
    let (st, _, _) = call(
        &svc,
        Some("bo"),
        "GET",
        "/streaming/resolve?url=spotify:track:abc",
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _, body) = call(&svc, Some("adm"), "GET", "/web/ConfigurationPages").await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        json_of(&body)
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["Name"] == "spotify_tidal")
    );
}
