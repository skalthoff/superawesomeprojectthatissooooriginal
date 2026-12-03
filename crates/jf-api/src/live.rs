//! What each device is playing right now, for `GET /Sessions` and the
//! dashboard. Kept in memory: it only matters while the server runs.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use tokio::sync::RwLock;

use crate::auth::Authed;
use crate::routes::playstate::PlaybackReport;

/// A device's current playback.
#[derive(Debug, Clone)]
pub struct NowPlaying {
    pub item_id: JfId,
    pub position_ticks: i64,
    pub is_paused: bool,
    pub play_session_id: Option<String>,
    pub media_source_id: Option<String>,
    pub audio_stream_index: Option<i32>,
    pub subtitle_stream_index: Option<i32>,
    pub updated: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct LiveSession {
    pub token: String,
    pub user_id: JfId,
    pub playing: Option<NowPlaying>,
    pub capabilities: serde_json::Value,
}

/// Live state per session token. Cheap to clone.
#[derive(Clone, Default)]
pub struct LiveSessions(Arc<RwLock<HashMap<String, LiveSession>>>);

impl LiveSessions {
    fn key(auth: &Authed) -> Option<(String, JfId)> {
        let (u, s) = auth.user.as_ref()?;
        Some((s.token.clone(), u.id))
    }

    async fn update(&self, auth: &Authed, f: impl FnOnce(&mut LiveSession)) {
        let Some((token, user_id)) = Self::key(auth) else {
            return;
        };
        let mut map = self.0.write().await;
        let s = map.entry(token.clone()).or_insert_with(|| LiveSession {
            token,
            user_id,
            playing: None,
            capabilities: serde_json::Value::Null,
        });
        f(s);
    }

    fn now_playing(item: JfId, r: &PlaybackReport) -> NowPlaying {
        NowPlaying {
            item_id: item,
            position_ticks: r.position_ticks.unwrap_or(0),
            is_paused: r.is_paused,
            play_session_id: r.play_session_id.clone(),
            media_source_id: r.media_source_id.clone(),
            audio_stream_index: r.audio_stream_index,
            subtitle_stream_index: r.subtitle_stream_index,
            updated: Utc::now(),
        }
    }

    pub async fn started(&self, auth: &Authed, item: JfId, r: &PlaybackReport) {
        self.update(auth, |s| s.playing = Some(Self::now_playing(item, r)))
            .await;
    }

    pub async fn progress(&self, auth: &Authed, item: JfId, r: &PlaybackReport) {
        self.update(auth, |s| s.playing = Some(Self::now_playing(item, r)))
            .await;
    }

    pub async fn stopped(&self, auth: &Authed) {
        self.update(auth, |s| s.playing = None).await;
    }

    pub async fn set_capabilities(&self, auth: &Authed, caps: serde_json::Value) {
        self.update(auth, |s| s.capabilities = caps).await;
    }

    /// The live state of a session, if any.
    pub async fn get(&self, token: &str) -> Option<LiveSession> {
        let mut s = self.0.read().await.get(token).cloned()?;
        // A player that stopped reporting for ten minutes is gone.
        if s.playing
            .as_ref()
            .is_some_and(|p| Utc::now() - p.updated > chrono::Duration::minutes(10))
        {
            s.playing = None;
        }
        Some(s)
    }
}
