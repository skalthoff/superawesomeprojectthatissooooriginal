//! Linked Spotify/Tidal accounts and sign-ins in progress.

use chrono::{Duration, Utc};
use jf_db::{Db, StreamingAccount};
use serde_json::json;

#[tokio::test]
async fn link_requests_are_single_use() {
    let db = Db::open_in_memory().await.unwrap();
    let u = db
        .create_user("s", None, &json!({}), &json!({}))
        .await
        .unwrap();
    db.start_streaming_link("st1", u.id, "spotify", "ver", "https://x/cb")
        .await
        .unwrap();
    let r = db.take_streaming_link("st1").await.unwrap().unwrap();
    assert_eq!(r.user_id, u.id);
    assert_eq!(r.provider, "spotify");
    assert_eq!(r.verifier, "ver");
    assert_eq!(r.redirect_uri, "https://x/cb");
    assert!(db.take_streaming_link("st1").await.unwrap().is_none());
    assert!(db.take_streaming_link("nope").await.unwrap().is_none());
}

#[tokio::test]
async fn accounts_save_refresh_and_unlink() {
    let db = Db::open_in_memory().await.unwrap();
    let u = db
        .create_user("s", None, &json!({}), &json!({}))
        .await
        .unwrap();
    let now = Utc::now();
    let a = StreamingAccount {
        user_id: u.id,
        provider: "tidal".into(),
        external_id: Some("123".into()),
        display_name: Some("s".into()),
        access_token: "a1".into(),
        refresh_token: Some("r1".into()),
        expires_at: now + Duration::hours(1),
        scopes: "user.read".into(),
        linked_at: now,
    };
    db.save_streaming_account(&a).await.unwrap();
    db.update_streaming_tokens(u.id, "tidal", "a2", None, now + Duration::hours(2))
        .await
        .unwrap();
    let got = db.streaming_account(u.id, "tidal").await.unwrap().unwrap();
    assert_eq!(got.access_token, "a2");
    assert_eq!(got.refresh_token.as_deref(), Some("r1"));
    assert_eq!(db.streaming_accounts(u.id).await.unwrap().len(), 1);
    assert_eq!(db.streaming_accounts_for("tidal").await.unwrap().len(), 1);
    assert!(db.delete_streaming_account(u.id, "tidal").await.unwrap());
    assert!(db.streaming_account(u.id, "tidal").await.unwrap().is_none());
}
