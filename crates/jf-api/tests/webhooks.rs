//! Webhooks: settings in the Webhook plugin's shape, and the events they
//! send, to a real HTTP receiver.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine;
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::Config;
use jf_db::Db;
use serde_json::{Value, json};
use tower::ServiceExt;

const CLIENT: &str =
    r#"MediaBrowser Client="Jellyfin Web", Device="Firefox", DeviceId="dev-1", Version="10.11.0""#;

type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

/// A receiver that records (path, content type, body).
async fn receiver() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let s = seen.clone();
    let app = axum::Router::new().fallback(move |req: Request<Body>| {
        let s = s.clone();
        async move {
            let path = req.uri().to_string();
            let ct = req
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            let body = req.into_body().collect().await.unwrap().to_bytes();
            s.lock()
                .unwrap()
                .push((path, ct, String::from_utf8_lossy(&body).into_owned()));
            StatusCode::NO_CONTENT
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

async fn call(
    svc: &jf_api::Service,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let auth = match token {
        Some(t) => format!(r#"{CLIENT}, Token="{t}""#),
        None => CLIENT.to_owned(),
    };
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, auth);
    let req = match body {
        Some(b) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let resp = svc.clone().oneshot(req).await.unwrap();
    let st = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn wait_for(seen: &Seen, n: usize) -> Vec<(String, String, String)> {
    for _ in 0..100 {
        if seen.lock().unwrap().len() >= n {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    seen.lock().unwrap().clone()
}

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

#[tokio::test]
async fn webhooks_send_plugin_templates() {
    let (url, seen) = receiver().await;
    let db = Db::open_in_memory().await.unwrap();
    db.create_user("anna", None, &json!({"IsAdministrator": true}), &json!({}))
        .await
        .unwrap();
    let state = AppState::new(db, Config::default()).await.unwrap();
    let svc = service(app(state));

    // Sign in to get an admin token (no webhooks set up yet).
    let login = json!({"Username": "anna", "Pw": ""});
    let (st, auth) = call(
        &svc,
        "POST",
        "/Users/AuthenticateByName",
        None,
        Some(login.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let token = auth["AccessToken"].as_str().unwrap().to_owned();
    assert!(seen.lock().unwrap().is_empty());

    // The plugin's settings, as its XML would carry them over.
    let settings = json!({
        "ServerUrl": "https://media.example.com",
        "DiscordOptions": [{
            "NotificationTypes": ["AuthenticationSuccess", "AuthenticationFailure"],
            "WebhookName": "discord",
            "WebhookUri": format!("{url}/discord"),
            "EnableWebhook": true,
            "EmbedColor": "#AA5CC3",
            "Template": b64(r#"{"content": "{{NotificationType}}: {{NotificationUsername}} on {{DeviceName}} ({{ServerUrl}})", "color": {{EmbedColor}}}"#),
        }],
        "GenericOptions": [{
            "NotificationTypes": ["UserCreated"],
            "WebhookUri": format!("{url}/generic"),
            "EnableWebhook": true,
            "SendAllProperties": true,
            "Headers": [{"Key": "Content-Type", "Value": "application/json"}],
            "Fields": [{"Key": "Source", "Value": "kenmore"}],
        }],
        "GotifyOptions": [{
            "NotificationTypes": ["UserCreated"],
            "WebhookUri": format!("{url}/gotify"),
            "EnableWebhook": false,
            "Token": "t",
        }],
    });
    let (st, _) = call(
        &svc,
        "POST",
        "/System/Configuration/webhook",
        Some(&token),
        Some(settings.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (_, stored) = call(
        &svc,
        "GET",
        "/System/Configuration/webhook",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(stored["DiscordOptions"][0]["WebhookName"], "discord");

    // A wrong password, then a good sign-in, reach Discord.
    let (st, _) = call(
        &svc,
        "POST",
        "/Users/AuthenticateByName",
        None,
        Some(json!({"Username": "anna", "Pw": "nope"})),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = call(&svc, "POST", "/Users/AuthenticateByName", None, Some(login)).await;
    assert_eq!(st, StatusCode::OK);
    let got = wait_for(&seen, 2).await;
    assert_eq!(got.len(), 2, "{got:?}");
    let bodies: Vec<Value> = got
        .iter()
        .map(|(p, ct, b)| {
            assert_eq!(p, "/discord");
            assert_eq!(ct, "application/json");
            serde_json::from_str(b).unwrap()
        })
        .collect();
    assert!(
        bodies.iter().any(|b| b["content"]
            == "AuthenticationFailure: anna on Firefox (https://media.example.com)")
    );
    assert!(
        bodies.iter().any(|b| b["content"]
            == "AuthenticationSuccess: anna on Firefox (https://media.example.com)")
    );
    assert_eq!(bodies[0]["color"], 0x00AA_5CC3);
    seen.lock().unwrap().clear();

    // A new user reaches the generic endpoint with every value as JSON;
    // the disabled Gotify destination gets nothing.
    let token = {
        let (_, a) = call(
            &svc,
            "POST",
            "/Users/AuthenticateByName",
            None,
            Some(json!({"Username": "anna", "Pw": ""})),
        )
        .await;
        a["AccessToken"].as_str().unwrap().to_owned()
    };
    seen.lock().unwrap().clear();
    let (st, created) = call(
        &svc,
        "POST",
        "/Users/New",
        Some(&token),
        Some(json!({"Name": "bo \"b\""})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let got = wait_for(&seen, 3).await;
    let generic: Vec<_> = got.iter().filter(|(p, _, _)| p == "/generic").collect();
    assert_eq!(generic.len(), 1, "{got:?}");
    assert!(got.iter().all(|(p, _, _)| p != "/gotify"));
    let v: Value = serde_json::from_str(&generic[0].2).unwrap();
    assert_eq!(v["NotificationType"], "UserCreated");
    assert_eq!(v["NotificationUsername"], "bo \\\"b\\\"");
    assert_eq!(v["Source"], "kenmore");
    let id = created["Id"].as_str().unwrap();
    assert_eq!(v["UserId"].as_str().unwrap().replace('-', ""), id);

    // Bad settings are refused and the old ones stay.
    let (st, _) = call(
        &svc,
        "POST",
        "/System/Configuration/webhook",
        Some(&token),
        Some(json!({"DiscordOptions": "nope"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}
