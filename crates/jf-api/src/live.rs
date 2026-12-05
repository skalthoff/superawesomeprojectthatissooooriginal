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
    /// As the client reports it: DirectPlay, DirectStream or Transcode.
    pub play_method: Option<String>,
    pub is_muted: bool,
    pub volume_level: Option<i32>,
    pub can_seek: bool,
    pub repeat_mode: Option<String>,
    pub playback_order: Option<String>,
    pub updated: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct LiveSession {
    pub token: String,
    pub user_id: JfId,
    pub playing: Option<NowPlaying>,
    pub capabilities: serde_json::Value,
    /// The item the device's user is looking at (`POST /Sessions/Viewing`).
    pub now_viewing: Option<JfId>,
    /// Other users watching on this device, as (id, name): their played
    /// state follows the session's playback too.
    pub additional_users: Vec<(JfId, String)>,
}

impl LiveSession {
    fn new(token: &str, user_id: JfId) -> Self {
        Self {
            token: token.to_owned(),
            user_id,
            playing: None,
            capabilities: serde_json::Value::Null,
            now_viewing: None,
            additional_users: Vec::new(),
        }
    }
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
        self.update_token(&token, user_id, f).await;
    }

    /// Change the live state of the session with `token`, owned by `user_id`.
    pub async fn update_token<T>(
        &self,
        token: &str,
        user_id: JfId,
        f: impl FnOnce(&mut LiveSession) -> T,
    ) -> T {
        let mut map = self.0.write().await;
        let s = map
            .entry(token.to_owned())
            .or_insert_with(|| LiveSession::new(token, user_id));
        f(s)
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
            play_method: r.play_method.clone(),
            is_muted: r.is_muted,
            volume_level: r.volume_level,
            can_seek: r.can_seek.unwrap_or(true),
            repeat_mode: r.repeat_mode.clone(),
            playback_order: r.playback_order.clone(),
            updated: Utc::now(),
        }
    }

    /// A playback started. Returns what the session was playing before if
    /// that is another item or play session the player never stopped: the
    /// caller closes it, as upstream does when a device moves on.
    pub async fn started(
        &self,
        auth: &Authed,
        item: JfId,
        r: &PlaybackReport,
    ) -> Option<(String, JfId, NowPlaying)> {
        let mut previous = None;
        self.update(auth, |s| {
            let new = Self::now_playing(item, r);
            if let Some(old) = s.playing.take()
                && (old.item_id != item || old.play_session_id != new.play_session_id)
            {
                previous = Some((s.token.clone(), s.user_id, old));
            }
            s.playing = Some(new);
        })
        .await;
        previous
    }

    pub async fn progress(&self, auth: &Authed, item: JfId, r: &PlaybackReport) {
        self.update(auth, |s| s.playing = Some(Self::now_playing(item, r)))
            .await;
    }

    pub async fn stopped(&self, auth: &Authed) {
        self.update(auth, |s| s.playing = None).await;
    }

    /// Drop a deleted user from every session they had joined.
    pub async fn remove_user(&self, user: JfId) {
        for s in self.0.write().await.values_mut() {
            s.additional_users.retain(|(u, _)| *u != user);
        }
    }

    /// Playbacks whose player hasn't reported for `quiet`: the player went
    /// away without saying it stopped. They are cleared and returned, as
    /// (token, user, what was playing).
    pub async fn take_stale(&self, quiet: chrono::Duration) -> Vec<(String, JfId, NowPlaying)> {
        let now = Utc::now();
        let mut map = self.0.write().await;
        map.values_mut()
            .filter(|s| s.playing.as_ref().is_some_and(|p| now - p.updated > quiet))
            .filter_map(|s| Some((s.token.clone(), s.user_id, s.playing.take()?)))
            .collect()
    }

    /// Whether anyone is playing anything (reported in the last few
    /// minutes), so background work can wait its turn.
    pub async fn anyone_playing(&self) -> bool {
        let now = Utc::now();
        self.0.read().await.values().any(|s| {
            s.playing
                .as_ref()
                .is_some_and(|p| now - p.updated <= chrono::Duration::minutes(5))
        })
    }

    /// What is playing now (not paused), in every session.
    pub async fn playing_now(&self) -> Vec<JfId> {
        let now = Utc::now();
        self.0
            .read()
            .await
            .values()
            .filter_map(|s| s.playing.as_ref())
            .filter(|p| !p.is_paused && now - p.updated <= chrono::Duration::minutes(5))
            .map(|p| p.item_id)
            .collect()
    }

    /// What a user is playing now, across their sessions.
    pub async fn playing_items(&self, user: JfId) -> Vec<JfId> {
        let now = Utc::now();
        self.0
            .read()
            .await
            .values()
            .filter(|s| s.user_id == user)
            .filter_map(|s| s.playing.as_ref())
            .filter(|p| now - p.updated <= chrono::Duration::minutes(10))
            .map(|p| p.item_id)
            .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stale_playbacks_are_taken_once() {
        let live = LiveSessions::default();
        let user = JfId::new_random();
        let item = JfId::new_random();
        let playing = |mins: i64| NowPlaying {
            item_id: item,
            position_ticks: 5,
            is_paused: false,
            play_session_id: None,
            media_source_id: None,
            audio_stream_index: None,
            subtitle_stream_index: None,
            play_method: None,
            is_muted: false,
            volume_level: None,
            can_seek: true,
            repeat_mode: None,
            playback_order: None,
            updated: Utc::now() - chrono::Duration::minutes(mins),
        };
        {
            let mut map = live.0.write().await;
            for (token, mins) in [("old", 15), ("new", 1)] {
                map.insert(
                    token.into(),
                    LiveSession {
                        playing: Some(playing(mins)),
                        ..LiveSession::new(token, user)
                    },
                );
            }
        }
        let stale = live.take_stale(chrono::Duration::minutes(10)).await;
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].0, "old");
        assert_eq!(stale[0].2.position_ticks, 5);
        assert!(live.get("old").await.unwrap().playing.is_none());
        assert!(live.get("new").await.unwrap().playing.is_some());
        assert!(
            live.take_stale(chrono::Duration::minutes(10))
                .await
                .is_empty()
        );
    }
}
