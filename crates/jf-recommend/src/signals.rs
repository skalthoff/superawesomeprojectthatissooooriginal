//! Turning the raw event log into plays, and plays into taste.
//!
//! A *play* is one playback of one item: the events of a play session, or
//! a single stop/finish/skip row when the client sent no session id (which
//! is how history imported from Playback Reporting arrives: one `stop` row
//! whose position is the time actually played).

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use jf_core::id::JfId;

use crate::input::{EventInput, EventKind};

/// Index of an item inside a built model.
pub type Ix = u32;

/// One playback of one item.
#[derive(Debug, Clone)]
pub struct Play {
    pub user: JfId,
    pub item: Ix,
    pub at: DateTime<Utc>,
    /// Played fraction, when it can be told.
    pub completion: Option<f32>,
    pub finished: bool,
    pub skipped: bool,
}

/// How a play should count, before time decay: positive for plays that
/// were enjoyed, negative for skips.
#[must_use]
pub fn outcome(p: &Play, is_audio: bool) -> f32 {
    if p.finished {
        return 1.0;
    }
    if is_audio {
        match p.completion {
            _ if p.skipped && p.completion.is_none_or(|c| c < 0.8) => -1.0,
            Some(c) if c >= 0.8 => 1.0,
            Some(c) if c < 0.25 => -0.6,
            Some(_) => 0.4,
            None => 0.6,
        }
    } else {
        match p.completion {
            Some(c) if c >= 0.85 => 1.0,
            // Started and abandoned almost at once: a mild "not for me".
            Some(c) if c < 0.08 => -0.2,
            Some(_) => 0.5,
            None if p.skipped => -0.2,
            None => 0.6,
        }
    }
}

#[derive(Default)]
struct Acc {
    at: Option<DateTime<Utc>>,
    max_pos: i64,
    duration: Option<i64>,
    finished: bool,
    skipped: bool,
    ended: bool,
}

impl Acc {
    fn take(&mut self, e: &EventInput) {
        self.at = Some(self.at.map_or(e.at, |a| a.min(e.at)));
        if let Some(p) = e.position_ticks {
            self.max_pos = self.max_pos.max(p);
        }
        if let Some(d) = e.duration_ticks.filter(|&d| d > 0) {
            self.duration = Some(d);
        }
        match e.kind {
            EventKind::Finish => {
                self.finished = true;
                self.ended = true;
            }
            EventKind::Skip => {
                self.skipped = true;
                self.ended = true;
            }
            EventKind::Stop => self.ended = true,
            _ => {}
        }
    }

    fn into_play(self, user: JfId, item: Ix, runtime: Option<i64>) -> Option<Play> {
        let at = self.at?;
        let duration = self.duration.or(runtime).filter(|&d| d > 0);
        let completion = match duration {
            Some(d) if self.max_pos > 0 || self.ended => {
                Some((self.max_pos as f64 / d as f64).clamp(0.0, 1.0) as f32)
            }
            _ => None,
        };
        Some(Play {
            user,
            item,
            at,
            completion,
            finished: self.finished,
            skipped: self.skipped,
        })
    }
}

/// Group events into plays, sorted by user then time.
pub fn plays(
    events: &[EventInput],
    index: &HashMap<JfId, Ix>,
    runtime: impl Fn(Ix) -> Option<i64>,
) -> Vec<Play> {
    let mut sessions: HashMap<(JfId, &str, Ix), Acc> = HashMap::new();
    let mut out = Vec::new();
    for e in events {
        let Some(&ix) = index.get(&e.item_id) else {
            continue;
        };
        if matches!(e.kind, EventKind::Favorite | EventKind::Unfavorite) {
            continue;
        }
        match e.play_session_id.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => sessions.entry((e.user_id, s, ix)).or_default().take(e),
            None => {
                // Without a session, a start says nothing a later stop won't.
                if e.kind == EventKind::Start {
                    continue;
                }
                let mut a = Acc::default();
                a.take(e);
                out.extend(a.into_play(e.user_id, ix, runtime(ix)));
            }
        }
    }
    for ((user, _, ix), acc) in sessions {
        out.extend(acc.into_play(user, ix, runtime(ix)));
    }
    out.sort_by(|a, b| a.user.cmp(&b.user).then(a.at.cmp(&b.at)));
    out
}

/// Weight of something that happened `at`, halving every `half_life_days`.
#[must_use]
pub fn decay(now: DateTime<Utc>, at: DateTime<Utc>, half_life_days: f64) -> f32 {
    let age = (now - at).num_seconds().max(0) as f64 / 86_400.0;
    0.5f64.powf(age / half_life_days) as f32
}

/// Squash a summed score so heavy repetition doesn't drown everything else.
#[must_use]
pub fn squash(x: f32) -> f32 {
    x.signum() * x.abs().ln_1p()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn ev(item: JfId, session: Option<&str>, kind: EventKind, pos: i64, secs: i64) -> EventInput {
        EventInput {
            user_id: JfId::default(),
            item_id: item,
            play_session_id: session.map(str::to_owned),
            kind,
            position_ticks: Some(pos),
            duration_ticks: None,
            at: Utc.timestamp_opt(1_700_000_000 + secs, 0).unwrap(),
        }
    }

    #[test]
    fn groups_a_session_into_one_play() {
        let item = JfId::new_random();
        let index = HashMap::from([(item, 0)]);
        let events = vec![
            ev(item, Some("a"), EventKind::Start, 0, 0),
            ev(item, Some("a"), EventKind::Stop, 90, 90),
        ];
        let p = plays(&events, &index, |_| Some(100));
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].completion, Some(0.9));
        assert!((outcome(&p[0], true) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn imported_stop_rows_are_single_plays() {
        let item = JfId::new_random();
        let index = HashMap::from([(item, 0)]);
        let events = vec![
            ev(item, None, EventKind::Stop, 10, 0),
            ev(item, None, EventKind::Stop, 100, 500),
        ];
        let p = plays(&events, &index, |_| Some(100));
        assert_eq!(p.len(), 2);
        assert!(outcome(&p[0], true) < 0.0, "10% of a song is a skip");
        assert!(outcome(&p[1], true) > 0.0);
    }

    #[test]
    fn skip_is_negative_and_finish_positive() {
        let item = JfId::new_random();
        let index = HashMap::from([(item, 0)]);
        let events = vec![
            ev(item, Some("a"), EventKind::Skip, 5, 0),
            ev(item, Some("b"), EventKind::Finish, 0, 10),
        ];
        let mut p = plays(&events, &index, |_| None);
        p.sort_by_key(|p| p.finished);
        assert!(outcome(&p[0], true) < 0.0);
        assert!(outcome(&p[1], false) > 0.0);
    }

    #[test]
    fn decay_halves() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
        let then = now - chrono::Duration::days(30);
        assert!((decay(now, then, 30.0) - 0.5).abs() < 1e-4);
    }
}
