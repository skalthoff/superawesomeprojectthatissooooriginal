//! Sessions and remote control as Jellyfin 12.4 does them: which sessions
//! a user may control, what a remote "play" sends, now-viewing, extra users
//! on a device, legacy `/PlayingItems` reports and account messages on the
//! socket.

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures_util::StreamExt;
use http_body_util::BodyExt;
use jf_api::{AppState, app, service};
use jf_core::config::Config;
use jf_db::{Db, NewSession};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn next_of(ws: &mut Ws, kind: &str) -> Value {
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

struct H {
    svc: jf_api::Service,
    addr: SocketAddr,
}

impl H {
    async fn call(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let req = Request::builder().method(method).uri(uri).header(
            header::AUTHORIZATION,
            format!(
                r#"MediaBrowser Client="Test", Device="{token}", DeviceId="{token}", Version="1", Token="{token}""#
            ),
        );
        let req = match body {
            Some(b) => req
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let resp = self.svc.clone().oneshot(req).await.unwrap();
        let st = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn ok(&self, token: &str, method: &str, uri: &str) -> Value {
        let (st, v) = self.call(token, method, uri, None).await;
        assert!(st.is_success(), "{method} {uri}: {st} {v}");
        v
    }

    async fn socket(&self, token: &str) -> Ws {
        let (mut ws, _) = tokio_tungstenite::connect_async(format!(
            "ws://{}/socket?api_key={token}&deviceId={token}",
            self.addr
        ))
        .await
        .unwrap();
        next_of(&mut ws, "ForceKeepAlive").await;
        ws
    }

    async fn session(&self, token: &str, device: &str) -> Value {
        let list = self.ok(token, "GET", "/Sessions").await;
        list.as_array()
            .unwrap()
            .iter()
            .find(|s| s["DeviceId"] == device)
            .unwrap_or_else(|| panic!("no session for {device}: {list}"))
            .clone()
    }
}

fn touch(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b"x").unwrap();
}

fn ids(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|i| i.as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn remote_control_viewing_extra_users_and_legacy_reports() {
    let media = tempfile::tempdir().unwrap();
    let m = media.path();
    touch(m, "tv/Show/Season 1/Show S01E01.mkv");
    touch(m, "tv/Show/Season 1/Show S01E02.mkv");
    touch(m, "tv/Show/Season 2/Show S02E01.mkv");

    let db = Db::open_in_memory().await.unwrap();
    let admin = db
        .create_user("admin", None, &json!({"IsAdministrator": true}), &json!({}))
        .await
        .unwrap();
    let bob = db
        .create_user("bob", None, &json!({"IsAdministrator": false}), &json!({}))
        .await
        .unwrap();
    for (token, user) in [("phone", admin.id), ("tv", admin.id), ("bobs", bob.id)] {
        db.create_session(
            token,
            &NewSession {
                user_id: user,
                device_id: token,
                device_name: token,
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
    let addr = listener.local_addr().unwrap();
    let svc = service(app(state.clone()));
    let served = svc.clone();
    tokio::spawn(async move {
        axum::serve(
            listener,
            axum::ServiceExt::<axum::extract::Request>::into_make_service_with_connect_info::<
                SocketAddr,
            >(served),
        )
        .await
        .unwrap();
    });
    let h = H { svc, addr };
    let (a, b) = (admin.id.to_n(), bob.id.to_n());

    let tv_path = m.join("tv").to_string_lossy().replace('/', "%2F");
    h.ok(
        "phone",
        "POST",
        &format!("/Library/VirtualFolders?collectionType=tvshows&name=Shows&paths={tv_path}"),
    )
    .await;
    let lib = h.ok("phone", "GET", "/Library/VirtualFolders").await[0]["ItemId"]
        .as_str()
        .unwrap()
        .to_owned();
    state
        .refresher
        .refresh_library(lib.parse().unwrap())
        .await
        .unwrap();
    let series = h
        .ok(
            "phone",
            "GET",
            "/Items?IncludeItemTypes=Series&Recursive=true",
        )
        .await["Items"][0]["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    let eps = h
        .ok(
            "phone",
            "GET",
            &format!("/Shows/{series}/Episodes?userId={a}"),
        )
        .await;
    let episodes: Vec<String> = eps["Items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["Id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(episodes.len(), 3);

    let mut tv = h.socket("tv").await;
    let tv_id = h.session("phone", "tv").await["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    let phone_id = h.session("phone", "phone").await["Id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Only devices with a socket can be controlled; the phone has none.
    let list = h
        .ok(
            "phone",
            "GET",
            &format!("/Sessions?ControllableByUserId={a}"),
        )
        .await;
    let devices: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["DeviceId"].as_str().unwrap())
        .collect();
    assert_eq!(devices, ["tv"]);
    // Bob may not ask for the admin, and can't control the admin's TV.
    let (st, _) = h
        .call(
            "bobs",
            "GET",
            &format!("/Sessions?ControllableByUserId={a}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let list = h
        .ok(
            "bobs",
            "GET",
            &format!("/Sessions?ControllableByUserId={b}"),
        )
        .await;
    assert_eq!(list, json!([]));

    // Playing a series plays its episodes in order, from the asked point.
    h.ok(
        "phone",
        "POST",
        &format!(
            "/Sessions/{tv_id}/Playing?playCommand=PlayNow&itemIds={series}&startPositionTicks=5&startIndex=1&mediaSourceId=ms"
        ),
    )
    .await;
    let play = next_of(&mut tv, "Play").await["Data"].clone();
    assert_eq!(ids(&play["ItemIds"]), episodes);
    assert_eq!(play["StartPositionTicks"], 5);
    assert_eq!(play["StartIndex"], 1);
    assert_eq!(play["MediaSourceId"], "ms");
    assert_eq!(play["PlayCommand"], "PlayNow");
    assert_eq!(play["ControllingUserId"], a);

    // One episode plays on through the series.
    h.ok(
        "phone",
        "POST",
        &format!(
            "/Sessions/{tv_id}/Playing?playCommand=PlayNow&itemIds={}",
            episodes[1]
        ),
    )
    .await;
    let play = next_of(&mut tv, "Play").await["Data"].clone();
    assert_eq!(ids(&play["ItemIds"]), episodes[1..]);

    // A shuffle is shuffled here and sent as PlayNow.
    h.ok(
        "phone",
        "POST",
        &format!("/Sessions/{tv_id}/Playing?playCommand=PlayShuffle&itemIds={series}"),
    )
    .await;
    let play = next_of(&mut tv, "Play").await["Data"].clone();
    assert_eq!(play["PlayCommand"], "PlayNow");
    let mut shuffled = ids(&play["ItemIds"]);
    shuffled.sort();
    let mut sorted = episodes.clone();
    sorted.sort();
    assert_eq!(shuffled, sorted);

    // Seek carries its position.
    h.ok(
        "phone",
        "POST",
        &format!("/Sessions/{tv_id}/Playing/Seek?seekPositionTicks=100"),
    )
    .await;
    let m = next_of(&mut tv, "Playstate").await;
    assert_eq!(m["Data"]["Command"], "Seek");
    assert_eq!(m["Data"]["SeekPositionTicks"], 100);

    // "Show this on the TV".
    h.ok(
        "phone",
        "POST",
        &format!("/Sessions/{tv_id}/Viewing?itemType=Series&itemId={series}&itemName=Show"),
    )
    .await;
    let m = next_of(&mut tv, "GeneralCommand").await;
    assert_eq!(m["Data"]["Name"], "DisplayContent");
    assert_eq!(m["Data"]["Arguments"]["ItemId"], series);
    assert_eq!(m["Data"]["Arguments"]["ItemType"], "Series");
    assert_eq!(m["Data"]["Arguments"]["ItemName"], "Show");

    // What a device is looking at.
    h.ok(
        "phone",
        "POST",
        &format!("/Sessions/Viewing?itemId={series}"),
    )
    .await;
    assert_eq!(
        h.session("phone", "phone").await["NowViewingItem"]["Id"],
        series
    );

    // Bob joins the phone; he then sees it, and his progress follows it.
    let (st, _) = h
        .call(
            "phone",
            "POST",
            &format!("/Sessions/{phone_id}/User/{a}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = h
        .call(
            "bobs",
            "POST",
            &format!("/Sessions/{phone_id}/User/{b}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    h.ok("phone", "POST", &format!("/Sessions/{phone_id}/User/{b}"))
        .await;
    let phone = h.session("phone", "phone").await;
    assert_eq!(
        phone["AdditionalUsers"],
        json!([{"UserId": b, "UserName": "bob"}])
    );
    h.session("bobs", "phone").await;

    let ep = &episodes[0];
    h.ok(
        "phone",
        "POST",
        &format!("/PlayingItems/{ep}?mediaSourceId={ep}&playMethod=DirectPlay&canSeek=true"),
    )
    .await;
    h.ok(
        "phone",
        "POST",
        &format!("/PlayingItems/{ep}/Progress?positionTicks=1000&isPaused=true&isMuted=true&repeatMode=RepeatAll"),
    )
    .await;
    let phone = h.session("phone", "phone").await;
    assert_eq!(phone["NowPlayingItem"]["Id"], *ep);
    assert_eq!(phone["PlayState"]["PositionTicks"], 1000);
    assert_eq!(phone["PlayState"]["IsPaused"], true);
    assert_eq!(phone["PlayState"]["IsMuted"], true);
    assert_eq!(phone["PlayState"]["RepeatMode"], "RepeatAll");
    let bobs = h
        .ok("bobs", "GET", &format!("/UserItems/{ep}/UserData"))
        .await;
    assert_eq!(bobs["PlaybackPositionTicks"], 1000);
    h.ok(
        "phone",
        "DELETE",
        &format!("/Users/{a}/PlayingItems/{ep}?positionTicks=2000"),
    )
    .await;
    assert!(
        h.session("phone", "phone")
            .await
            .get("NowPlayingItem")
            .is_none()
    );
    let (st, _) = h
        .call(
            "bobs",
            "POST",
            &format!("/Users/{a}/PlayingItems/{ep}"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    h.ok("phone", "DELETE", &format!("/Sessions/{phone_id}/User/{b}"))
        .await;
    assert_eq!(
        h.session("phone", "phone").await["AdditionalUsers"],
        json!([])
    );

    // Account changes reach the user's devices.
    let (st, _) = h
        .call(
            "phone",
            "POST",
            &format!("/Users/{a}/Configuration"),
            Some(json!({"EnableNextEpisodeAutoPlay": false})),
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let m = next_of(&mut tv, "UserUpdated").await;
    assert_eq!(m["Data"]["Id"], a);
    assert_eq!(
        m["Data"]["Configuration"]["EnableNextEpisodeAutoPlay"],
        false
    );

    // With auto-play off, one episode is just that episode.
    h.ok(
        "phone",
        "POST",
        &format!("/Sessions/{tv_id}/Playing?itemIds={}", episodes[0]),
    )
    .await;
    let play = next_of(&mut tv, "Play").await["Data"].clone();
    assert_eq!(ids(&play["ItemIds"]), episodes[..1]);

    // A user who joins the TV may control it; before that they may not.
    let (st, _) = h
        .call(
            "bobs",
            "POST",
            &format!("/Sessions/{tv_id}/Playing/Pause"),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    h.ok("phone", "POST", &format!("/Sessions/{tv_id}/User/{b}"))
        .await;
    h.ok("bobs", "POST", &format!("/Sessions/{tv_id}/Playing/Pause"))
        .await;
    let m = next_of(&mut tv, "Playstate").await;
    assert_eq!(m["Data"]["Command"], "Pause");
    let list = h
        .ok(
            "bobs",
            "GET",
            &format!("/Sessions?ControllableByUserId={b}"),
        )
        .await;
    assert_eq!(list[0]["DeviceId"], "tv");
    h.ok("phone", "DELETE", &format!("/Sessions/{tv_id}/User/{b}"))
        .await;

    // A collection plays its members' contents.
    let coll = h
        .ok(
            "phone",
            "POST",
            &format!("/Collections?name=Box&ids={series}"),
        )
        .await["Id"]
        .as_str()
        .unwrap()
        .to_owned();
    h.ok(
        "phone",
        "POST",
        &format!("/Sessions/{tv_id}/Playing?itemIds={coll}"),
    )
    .await;
    let play = next_of(&mut tv, "Play").await["Data"].clone();
    assert_eq!(ids(&play["ItemIds"]), episodes);

    // Deleting a joined user leaves the device's reports working.
    h.ok("phone", "POST", &format!("/Sessions/{phone_id}/User/{b}"))
        .await;
    let mut bobs_ws = h.socket("bobs").await;
    h.ok("phone", "DELETE", &format!("/Users/{b}")).await;
    let m = next_of(&mut bobs_ws, "UserDeleted").await;
    assert_eq!(m["Data"], b);
    assert_eq!(
        h.session("phone", "phone").await["AdditionalUsers"],
        json!([])
    );
    h.ok(
        "phone",
        "POST",
        &format!("/PlayingItems/{ep}/Progress?positionTicks=3000"),
    )
    .await;
}
