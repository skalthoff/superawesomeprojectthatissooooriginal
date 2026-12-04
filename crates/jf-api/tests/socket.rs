//! `/socket`: keep-alive, the session feed, and remote control between two
//! devices, over a real connection.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use jf_api::{AppState, app, service};
use jf_core::config::Config;
use jf_db::{Db, NewSession};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

async fn next_of(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    kind: &str,
) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let m = ws.next().await.unwrap().unwrap();
            if let Message::Text(t) = m {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["MessageType"] == kind {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind} message"))
}

/// A bare HTTP/1.1 request; returns the raw response.
async fn request(addr: SocketAddr, token: &str, path: String, method: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: x\r\nAuthorization: MediaBrowser Client=\"Test\", \
         Device=\"d\", DeviceId=\"d\", Version=\"1\", Token=\"{token}\"\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

#[tokio::test]
async fn socket_keep_alive_sessions_and_remote_control() {
    let db = Db::open_in_memory().await.unwrap();
    let user = db
        .create_user("admin", None, &json!({"IsAdministrator": true}), &json!({}))
        .await
        .unwrap();
    for (token, dev) in [("tok-phone", "phone"), ("tok-tv", "tv")] {
        db.create_session(
            token,
            &NewSession {
                user_id: user.id,
                device_id: dev,
                device_name: dev,
                client: "Test",
                app_version: "1",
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
            ..Config::default()
        },
    )
    .await
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let svc = service(app(state.clone()));
    tokio::spawn(async move {
        axum::serve(
            listener,
            axum::ServiceExt::<axum::extract::Request>::into_make_service_with_connect_info::<
                SocketAddr,
            >(svc),
        )
        .await
        .unwrap();
    });

    let (mut tv, _) =
        tokio_tungstenite::connect_async(format!("ws://{addr}/socket?api_key=tok-tv&deviceId=tv"))
            .await
            .unwrap();
    let hello = next_of(&mut tv, "ForceKeepAlive").await;
    assert_eq!(hello["Data"], 60);
    tv.send(Message::Text(r#"{"MessageType":"KeepAlive"}"#.into()))
        .await
        .unwrap();
    next_of(&mut tv, "KeepAlive").await;

    // The session list says the TV can be remote controlled, by a hashed id.
    let http_as = |token: &'static str, path: String, method: &'static str| {
        request(addr, token, path, method)
    };
    let http = |path: String, method: &'static str| request(addr, "tok-phone", path, method);
    let list = http("/Sessions".into(), "GET").await;
    let body = &list[list.find("\r\n\r\n").unwrap() + 4..];
    let body = if body.starts_with('[') {
        body.to_owned()
    } else {
        // chunked: take the first chunk's payload
        body.split("\r\n").nth(1).unwrap().to_owned()
    };
    let sessions: Value = serde_json::from_str(&body).unwrap();
    let tv_session = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["DeviceId"] == "tv")
        .unwrap()
        .clone();
    let tv_id = tv_session["Id"].as_str().unwrap().to_owned();
    assert_ne!(tv_id, "tok-tv");
    assert!(!tv_id.contains("tok"));
    assert_eq!(tv_session["SupportsRemoteControl"], true);

    // The phone pauses the TV.
    let r = http(format!("/Sessions/{tv_id}/Playing/Pause"), "POST").await;
    assert!(r.starts_with("HTTP/1.1 204"), "{r}");
    let m = next_of(&mut tv, "Playstate").await;
    assert_eq!(m["Data"]["Command"], "Pause");

    let r = http(format!("/Sessions/{tv_id}/Command/GoHome"), "POST").await;
    assert!(r.starts_with("HTTP/1.1 204"), "{r}");
    let m = next_of(&mut tv, "GeneralCommand").await;
    assert_eq!(m["Data"]["Name"], "GoHome");

    // An unknown session is a 404.
    let r = http(
        "/Sessions/00000000000000000000000000000000/Playing/Pause".into(),
        "POST",
    )
    .await;
    assert!(r.starts_with("HTTP/1.1 404"), "{r}");

    // Sessions on request.
    tv.send(Message::Text(
        r#"{"MessageType":"SessionsStart","Data":"0,1000"}"#.into(),
    ))
    .await
    .unwrap();
    let m = next_of(&mut tv, "Sessions").await;
    assert!(m["Data"].as_array().unwrap().len() >= 2);

    // Admins hear when a task ends, and (once asked) when the activity
    // log grows.
    tv.send(Message::Text(
        r#"{"MessageType":"ActivityLogEntryStart","Data":"0,1000"}"#.into(),
    ))
    .await
    .unwrap();
    let task = jf_core::id::JfId::for_item("", "CleanActivityLogTask", false).to_n();
    let r = http(format!("/ScheduledTasks/Running/{task}"), "POST").await;
    assert!(r.starts_with("HTTP/1.1 204"), "{r}");
    let m = next_of(&mut tv, "ScheduledTaskEnded").await;
    assert_eq!(m["Data"]["Key"], "CleanActivityLog");
    assert_eq!(m["Data"]["Status"], "Completed");
    let bad_login = {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let body = r#"{"Username":"nobody","Pw":"x"}"#;
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "POST /Users/AuthenticateByName HTTP/1.1\r\nHost: x\r\n\
             Authorization: MediaBrowser Client=\"Test\", Device=\"x\", DeviceId=\"x\", Version=\"1\"\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    };
    assert!(bad_login.starts_with("HTTP/1.1 401"), "{bad_login}");
    next_of(&mut tv, "ActivityLogEntry").await;

    // Logging the TV out closes its socket.
    let r = http_as("tok-tv", "/Sessions/Logout".into(), "POST").await;
    assert!(r.starts_with("HTTP/1.1 204"), "{r}");
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match tv.next().await {
                None | Some(Err(_) | Ok(Message::Close(_))) => return,
                Some(Ok(_)) => {}
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "socket still open after logout");
}
