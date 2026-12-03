//! End-to-end: the setup wizard and login, as Jellyfin Web drives them.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::Config;
use jf_db::Db;
use serde_json::{Value, json};
use tower::ServiceExt;

const CLIENT: &str =
    r#"MediaBrowser Client="Jellyfin Web", Device="Firefox", DeviceId="dev-1", Version="10.11.0""#;

struct Harness {
    svc: jf_api::Service,
}

impl Harness {
    async fn new() -> Self {
        let db = Db::open_in_memory().await.unwrap();
        let state = AppState::new(db, Config::default()).await.unwrap();
        Self {
            svc: service(app(state)),
        }
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        auth: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(uri);
        let header_value = match auth {
            Some(token) => format!(r#"{CLIENT}, Token="{token}""#),
            None => CLIENT.to_owned(),
        };
        req = req.header(header::AUTHORIZATION, header_value);
        let req = match body {
            Some(b) => req
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let resp = self.svc.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }
}

#[tokio::test]
async fn wizard_then_login() {
    let h = Harness::new().await;

    // Fresh server: wizard not completed, public info available.
    let (st, info) = h.call("GET", "/System/Info/Public", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(info["StartupWizardCompleted"], false);
    assert_eq!(info["Id"].as_str().unwrap().len(), 32);

    // Wizard steps, unauthenticated.
    let (st, _) = h
        .call(
            "POST",
            "/Startup/Configuration",
            None,
            Some(json!({
                "ServerName": "kenmore", "UICulture": "en-US",
                "MetadataCountryCode": "US", "PreferredMetadataLanguage": "en"
            })),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, user) = h.call("GET", "/Startup/User", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(user["Name"].is_string());
    let (st, _) = h.call("POST", "/Startup/Complete", None, None).await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "can't finish before the admin has a password"
    );
    let (st, _) = h
        .call(
            "POST",
            "/Startup/User",
            None,
            Some(json!({"Name": "S", "Password": ""})),
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "empty password rejected");
    let (st, _) = h
        .call(
            "POST",
            "/Startup/User",
            None,
            Some(json!({"Name": "S", "Password": "hunter2"})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = h
        .call(
            "POST",
            "/Startup/RemoteAccess",
            None,
            Some(json!({"EnableRemoteAccess": true, "EnableAutomaticPortMapping": false})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = h.call("POST", "/Startup/Complete", None, None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Wizard is now closed to anonymous callers.
    let (_, info) = h.call("GET", "/System/Info/Public", None, None).await;
    assert_eq!(info["StartupWizardCompleted"], true);
    assert_eq!(info["ServerName"], "kenmore");
    let (st, _) = h.call("GET", "/Startup/Configuration", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Login: wrong password fails, right one (any name case) works.
    let (st, _) = h
        .call(
            "POST",
            "/Users/AuthenticateByName",
            None,
            Some(json!({"Username": "S", "Pw": "nope"})),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, auth) = h
        .call(
            "POST",
            "/Users/AuthenticateByName",
            None,
            Some(json!({"Username": "s", "Pw": "hunter2"})),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let token = auth["AccessToken"].as_str().unwrap().to_owned();
    assert_eq!(auth["User"]["Name"], "S");
    assert_eq!(auth["User"]["Policy"]["IsAdministrator"], true);
    assert_eq!(auth["SessionInfo"]["DeviceId"], "dev-1");
    assert_eq!(auth["ServerId"], info["Id"]);

    // Authenticated calls, including the lowercase path variant.
    let (st, me) = h.call("GET", "/users/me", Some(&token), None).await;
    assert_eq!(st, StatusCode::OK);
    let uid = me["Id"].as_str().unwrap().to_owned();
    let (st, _) = h
        .call("GET", &format!("/Users/{uid}"), Some(&token), None)
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = h.call("GET", "/System/Info", Some(&token), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = h
        .call("GET", "/Startup/Configuration", Some(&token), None)
        .await;
    assert_eq!(st, StatusCode::OK, "admins can still open the wizard");

    // Token via query string works too.
    let (st, _) = h
        .call("GET", &format!("/Users/Me?api_key={token}"), None, None)
        .await;
    assert_eq!(st, StatusCode::OK);

    // Quick Connect: the TV asks for a code, the signed-in browser approves
    // it, and the TV signs in with its secret, once.
    let (st, enabled) = h.call("GET", "/QuickConnect/Enabled", None, None).await;
    assert_eq!((st, enabled), (StatusCode::OK, json!(true)));
    let (st, qc) = h.call("POST", "/QuickConnect/Initiate", None, None).await;
    assert_eq!(st, StatusCode::OK);
    let code = qc["Code"].as_str().unwrap().to_owned();
    let secret = qc["Secret"].as_str().unwrap().to_owned();
    assert_eq!(code.len(), 6);
    let poll = format!("/QuickConnect/Connect?Secret={secret}");
    assert_eq!(
        h.call("GET", &poll, None, None).await.1["Authenticated"],
        false
    );
    let tv_login = json!({ "Secret": secret });
    let (st, _) = h
        .call(
            "POST",
            "/Users/AuthenticateWithQuickConnect",
            None,
            Some(tv_login.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _) = h
        .call(
            "POST",
            "/QuickConnect/Authorize?Code=000000x",
            Some(&token),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, ok) = h
        .call(
            "POST",
            &format!("/QuickConnect/Authorize?Code={code}"),
            Some(&token),
            None,
        )
        .await;
    assert_eq!((st, ok), (StatusCode::OK, json!(true)));
    assert_eq!(
        h.call("GET", &poll, None, None).await.1["Authenticated"],
        true
    );
    let (st, tv) = h
        .call(
            "POST",
            "/Users/AuthenticateWithQuickConnect",
            None,
            Some(tv_login.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let tv_token = tv["AccessToken"].as_str().unwrap().to_owned();
    assert_ne!(tv_token, token);
    assert_eq!(
        h.call("GET", "/Users/Me", Some(&tv_token), None).await.0,
        StatusCode::OK
    );
    let (st, _) = h
        .call(
            "POST",
            "/Users/AuthenticateWithQuickConnect",
            None,
            Some(tv_login),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // The harness sends one device id, so that sign-in replaced the
    // browser's session, as a second sign-in on one device does.
    assert_eq!(
        h.call("GET", "/Users/Me", Some(&token), None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let token = tv_token;

    // Logout invalidates the token.
    let (st, _) = h.call("POST", "/Sessions/Logout", Some(&token), None).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let (st, _) = h.call("GET", "/Users/Me", Some(&token), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn localization_tables() {
    let h = Harness::new().await;
    let (st, cultures) = h.call("GET", "/Localization/Cultures", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        cultures
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["TwoLetterISOLanguageName"] == "en")
    );
    let (_, countries) = h.call("GET", "/Localization/Countries", None, None).await;
    assert!(
        countries
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["TwoLetterISORegionName"] == "US")
    );
    let (_, options) = h.call("GET", "/Localization/Options", None, None).await;
    assert!(
        options
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["Value"] == "en-US")
    );
}

#[tokio::test]
async fn unknown_routes_404() {
    let h = Harness::new().await;
    let (st, _) = h.call("GET", "/Nope", None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn health_needs_no_auth() {
    let h = Harness::new().await;
    for path in ["/health", "/Health"] {
        let req = Request::builder().uri(path).body(Body::empty()).unwrap();
        let resp = h.svc.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path}");
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&bytes[..], b"Healthy");
    }
}
