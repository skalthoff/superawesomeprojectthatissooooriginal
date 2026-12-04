//! Accounts and `UserPolicy`: lockout, devices, session limits, access
//! schedules, playback and download rights, profile pictures, password
//! reset and device names.

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine;
use chrono::Datelike;
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::Config;
use jf_db::{Db, NewSession};
use serde_json::{Value, json};
use tower::ServiceExt;

fn client(device: &str) -> String {
    if device.is_empty() {
        return r#"MediaBrowser Client="Jellyfin Web", Device="Firefox", Version="10.11.0""#.into();
    }
    format!(
        r#"MediaBrowser Client="Jellyfin Web", Device="Firefox", DeviceId="{device}", Version="10.11.0""#
    )
}

struct Harness {
    svc: jf_api::Service,
    admin_token: String,
    admin: String,
    data: tempfile::TempDir,
    _cache: tempfile::TempDir,
}

struct Resp {
    status: StatusCode,
    body: Vec<u8>,
    content_type: String,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

impl Harness {
    async fn new() -> Self {
        let db = Db::open_in_memory().await.unwrap();
        let admin = db
            .create_user("admin", None, &json!({"IsAdministrator": true}), &json!({}))
            .await
            .unwrap();
        db.create_session(
            "admintoken",
            &NewSession {
                user_id: admin.id,
                device_id: "admin-dev",
                device_name: "Firefox",
                client: "Jellyfin Web",
                app_version: "10.11.0",
            },
        )
        .await
        .unwrap();
        let data = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: data.path().to_owned(),
            cache_dir: cache.path().to_owned(),
            ..Config::default()
        };
        let state = AppState::new(db, config).await.unwrap();
        Self {
            svc: service(app(state)),
            admin_token: "admintoken".into(),
            admin: admin.id.to_string(),
            data,
            _cache: cache,
        }
    }

    async fn send(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        device: &str,
        content_type: &str,
        body: Body,
    ) -> Resp {
        let auth = match token {
            Some(t) => format!(r#"{}, Token="{t}""#, client(device)),
            None => client(device),
        };
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, auth)
            .header(header::CONTENT_TYPE, content_type)
            .body(body)
            .unwrap();
        let resp = self.svc.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let body = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        Resp {
            status,
            body,
            content_type,
        }
    }

    async fn call(&self, method: &str, uri: &str, token: Option<&str>, body: Value) -> Resp {
        self.send(
            method,
            uri,
            token,
            "test-dev",
            "application/json",
            Body::from(body.to_string()),
        )
        .await
    }

    async fn admin(&self, method: &str, uri: &str, body: Value) -> Resp {
        self.call(method, uri, Some(&self.admin_token.clone()), body)
            .await
    }

    async fn login_on(&self, device: &str, name: &str, pw: &str) -> Resp {
        self.send(
            "POST",
            "/Users/AuthenticateByName",
            None,
            device,
            "application/json",
            Body::from(json!({"Username": name, "Pw": pw}).to_string()),
        )
        .await
    }

    async fn login(&self, name: &str, pw: &str) -> Resp {
        self.login_on("test-dev", name, pw).await
    }

    /// A non-admin user with a password, and their policy changes.
    async fn user(&self, name: &str, pw: &str, policy: Value) -> String {
        let r = self
            .admin("POST", "/Users/New", json!({"Name": name, "Password": pw}))
            .await;
        assert_eq!(r.status, StatusCode::OK);
        let id = r.json()["Id"].as_str().unwrap().to_owned();
        if !policy.as_object().unwrap().is_empty() {
            let r = self
                .admin("POST", &format!("/Users/{id}/Policy"), policy)
                .await;
            assert_eq!(r.status, StatusCode::NO_CONTENT);
        }
        id
    }

    async fn token(&self, name: &str, pw: &str) -> String {
        let r = self.login(name, pw).await;
        assert_eq!(r.status, StatusCode::OK, "login {name}");
        r.json()["AccessToken"].as_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn wrong_passwords_lock_the_account() {
    let h = Harness::new().await;
    // Web sends 0 for "default", which upstream stores as 3.
    let kid = h
        .user("kid", "right", json!({"LoginAttemptsBeforeLockout": 0}))
        .await;
    let u = h
        .admin("GET", &format!("/Users/{kid}"), Value::Null)
        .await
        .json();
    assert_eq!(u["Policy"]["LoginAttemptsBeforeLockout"], 3);

    // A success clears the count.
    assert_eq!(
        h.login("kid", "wrong").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(h.login("kid", "right").await.status, StatusCode::OK);
    let u = h
        .admin("GET", &format!("/Users/{kid}"), Value::Null)
        .await
        .json();
    assert_eq!(u["Policy"]["InvalidLoginAttemptCount"], 0);

    for _ in 0..3 {
        assert_eq!(
            h.login("kid", "wrong").await.status,
            StatusCode::UNAUTHORIZED
        );
    }
    let u = h
        .admin("GET", &format!("/Users/{kid}"), Value::Null)
        .await
        .json();
    assert_eq!(u["Policy"]["IsDisabled"], true);
    assert_eq!(u["Policy"]["InvalidLoginAttemptCount"], 3);
    assert_eq!(h.login("kid", "right").await.status, StatusCode::FORBIDDEN);

    // The last administrator is never locked out.
    let r = h
        .admin(
            "POST",
            &format!("/Users/{}/Policy", h.admin),
            json!({"LoginAttemptsBeforeLockout": 1}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        h.login("admin", "nope").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(h.login("admin", "").await.status, StatusCode::OK);
}

#[tokio::test]
async fn devices_sessions_and_schedules_limit_sign_in() {
    let h = Harness::new().await;
    h.user(
        "kid",
        "pw",
        json!({"EnableAllDevices": false, "EnabledDevices": ["tv-1"], "MaxActiveSessions": 1}),
    )
    .await;
    assert_eq!(
        h.login_on("phone", "kid", "pw").await.status,
        StatusCode::FORBIDDEN
    );
    // Leaving the device id out doesn't get around the list.
    assert_eq!(
        h.login_on("", "kid", "pw").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(h.login_on("tv-1", "kid", "pw").await.status, StatusCode::OK);
    // Signing in again on the same device replaces its session.
    assert_eq!(h.login_on("tv-1", "kid", "pw").await.status, StatusCode::OK);

    h.user("teen", "pw", json!({"MaxActiveSessions": 1})).await;
    assert_eq!(h.login_on("a", "teen", "pw").await.status, StatusCode::OK);
    assert_eq!(
        h.login_on("b", "teen", "pw").await.status,
        StatusCode::FORBIDDEN
    );

    // A schedule for a day that isn't today: signed-in requests stop too.
    let other_day = match chrono::Local::now().weekday() {
        chrono::Weekday::Mon => "Tuesday",
        _ => "Monday",
    };
    let night = h.user("night", "pw", json!({})).await;
    let token = h.token("night", "pw").await;
    assert_eq!(
        h.call("GET", "/Users/Me", Some(&token), Value::Null)
            .await
            .status,
        StatusCode::OK
    );
    let r = h
        .admin(
            "POST",
            &format!("/Users/{night}/Policy"),
            json!({"AccessSchedules": [{"DayOfWeek": other_day, "StartHour": 0, "EndHour": 24}]}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(
        h.call("GET", "/Users/Me", Some(&token), Value::Null)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(h.login("night", "pw").await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn playback_download_and_preference_rights() {
    let h = Harness::new().await;
    let item = jf_core::id::JfId::new_random();
    h.user(
        "kid",
        "pw",
        json!({"EnableMediaPlayback": false, "EnableContentDownloading": false,
               "EnableUserPreferenceAccess": false}),
    )
    .await;
    let kid = h.token("kid", "pw").await;
    // The right is checked before the item is looked up.
    for uri in [
        format!("/Items/{item}/PlaybackInfo"),
        format!("/Items/{item}/Download"),
        format!("/Videos/{item}/stream.mkv"),
        format!("/Audio/{item}/universal"),
    ] {
        let r = h.call("GET", &uri, Some(&kid), Value::Null).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{uri}");
        let r = h.admin("GET", &uri, Value::Null).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{uri} as admin");
    }

    // No settings changes of their own; admins still can.
    let me = h
        .call("GET", "/Users/Me", Some(&kid), Value::Null)
        .await
        .json();
    let id = me["Id"].as_str().unwrap();
    let r = h
        .call(
            "POST",
            &format!("/Users/{id}/Configuration"),
            Some(&kid),
            json!({"SubtitleMode": "Always"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = h
        .admin(
            "POST",
            &format!("/Users/{id}/Configuration"),
            json!({"SubtitleMode": "Always"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn profile_pictures() {
    let h = Harness::new().await;
    let mut png = Vec::new();
    image::RgbImage::from_pixel(64, 64, image::Rgb([10, 120, 200]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let admin = h.admin.clone();

    let r = h
        .send(
            "POST",
            &format!("/UserImage?userId={admin}"),
            Some("admintoken"),
            "test-dev",
            "image/png",
            Body::from(b64.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let u = h
        .admin("GET", &format!("/Users/{admin}"), Value::Null)
        .await
        .json();
    let tag = u["PrimaryImageTag"].as_str().unwrap().to_owned();

    // Shown on the login screen, so no sign-in is needed.
    for uri in [
        format!("/UserImage?userId={admin}&tag={tag}"),
        format!("/Users/{admin}/Images/Primary?tag={tag}"),
        format!("/Users/{admin}/Images/Primary/0"),
    ] {
        let r = h
            .send("GET", &uri, None, "test-dev", "text/plain", Body::empty())
            .await;
        assert_eq!(r.status, StatusCode::OK, "{uri}");
        assert_eq!(r.content_type, "image/png");
        assert_eq!(r.body, png);
    }
    let r = h
        .send(
            "GET",
            &format!("/UserImage?userId={admin}&maxWidth=32"),
            None,
            "test-dev",
            "text/plain",
            Body::empty(),
        )
        .await;
    assert_eq!(image::load_from_memory(&r.body).unwrap().width(), 32);

    // Not an image; not someone else's.
    let r = h
        .send(
            "POST",
            &format!("/Users/{admin}/Images/Primary"),
            Some("admintoken"),
            "test-dev",
            "image/png",
            Body::from("aGVsbG8="),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    h.user("kid", "pw", json!({})).await;
    let kid = h.token("kid", "pw").await;
    let r = h
        .send(
            "POST",
            &format!("/UserImage?userId={admin}"),
            Some(&kid),
            "test-dev",
            "image/png",
            Body::from(b64.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let r = h
        .admin(
            "DELETE",
            &format!("/Users/{admin}/Images/Primary"),
            Value::Null,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let u = h
        .admin("GET", &format!("/Users/{admin}"), Value::Null)
        .await
        .json();
    assert!(u.get("PrimaryImageTag").is_none());
    let r = h
        .send(
            "GET",
            &format!("/UserImage?userId={admin}"),
            None,
            "test-dev",
            "text/plain",
            Body::empty(),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let left = std::fs::read_dir(h.data.path().join("users"))
        .unwrap()
        .flat_map(|d| std::fs::read_dir(d.unwrap().path()).unwrap())
        .count();
    assert_eq!(left, 0, "the file is removed");
}

#[tokio::test]
async fn forgot_password_pin_resets_it() {
    let h = Harness::new().await;
    h.user("kid", "forgotten", json!({})).await;
    let r = h
        .call(
            "POST",
            "/Users/ForgotPassword",
            None,
            json!({"EnteredUsername": "kid"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let v = r.json();
    assert_eq!(v["Action"], "PinCode");
    let file: Value =
        serde_json::from_slice(&std::fs::read(v["PinFile"].as_str().unwrap()).unwrap()).unwrap();
    let pin = file["Pin"].as_str().unwrap().to_owned();

    let r = h
        .call(
            "POST",
            "/Users/ForgotPassword/Pin",
            None,
            json!({"Pin": "00-00-00-00"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = h
        .call(
            "POST",
            "/Users/ForgotPassword/Pin",
            None,
            json!({"Pin": pin.replace('-', "")}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["UsersReset"], json!(["kid"]));
    assert_eq!(h.login("kid", &pin).await.status, StatusCode::OK);
    assert_eq!(
        h.login("kid", "forgotten").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert!(!std::path::Path::new(v["PinFile"].as_str().unwrap()).exists());
}

#[tokio::test]
async fn user_list_filters_id_sign_in_and_device_names() {
    let h = Harness::new().await;
    let kid = h.user("kid", "pw", json!({"IsHidden": false})).await;
    let names = |v: Value| -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|u| u["Name"].as_str().unwrap().to_owned())
            .collect()
    };
    let r = h.admin("GET", "/Users?IsHidden=false", Value::Null).await;
    assert_eq!(names(r.json()), ["kid"]);
    let r = h
        .admin("GET", "/Users?IsHidden=true&IsDisabled=false", Value::Null)
        .await;
    assert_eq!(names(r.json()), ["admin"]);

    // The legacy sign-in by id.
    let r = h
        .call(
            "POST",
            &format!("/Users/{kid}/Authenticate?pw=pw"),
            None,
            Value::Null,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.json()["AccessToken"].is_string());
    let r = h
        .call(
            "POST",
            &format!("/Users/{kid}/Authenticate?pw=no"),
            None,
            Value::Null,
        )
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    // Easy passwords are gone upstream; 12.x refuses.
    let r = h
        .admin(
            "POST",
            &format!("/Users/{kid}/EasyPassword"),
            json!({"NewPw": "1234"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Renaming a device.
    let r = h
        .admin(
            "POST",
            "/Devices/Options?Id=test-dev",
            json!({"CustomName": "Den TV"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = h
        .admin("GET", "/Devices/Options?Id=test-dev", Value::Null)
        .await;
    assert_eq!(r.json()["CustomName"], "Den TV");
    let r = h.admin("GET", "/Devices", Value::Null).await.json();
    let dev = r["Items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["Id"] == "test-dev")
        .unwrap()
        .clone();
    assert_eq!(dev["Name"], "Den TV");
    assert_eq!(dev["CustomName"], "Den TV");
}
