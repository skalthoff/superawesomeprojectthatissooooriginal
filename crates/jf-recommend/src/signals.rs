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
    /// When the play's last event came in.
    pub ended: DateTime<Utc>,
    /// Wall-clock time spent paused, when start and end are both known:
    /// time between them less the time actually played.
    pub paused_secs: Option<f64>,
    /// Both the start and the end of the play were seen, so `ended` is
    /// really when it ended. Imported history is a single row: it isn't.
    pub timed: bool,
    /// The listener stopped listening after this track: it ended unfinished
    /// and nothing else played for a while. Set by [`mark_listening_breaks`].
    pub listening_stopped: bool,
}

/// A pause this long is the listener walking away, not a short interruption.
pub const LONG_PAUSE_SECS: f64 = 20.0 * 60.0;

/// What a long pause says about a track (music only): paused for 20+
/// minutes and never finished is a walk-away; paused that long but then
/// resumed and finished is an interruption, which counts for much less.
#[must_use]
pub fn pause_penalty(p: &Play) -> f32 {
    let long_pause = p.paused_secs.is_some_and(|s| s >= LONG_PAUSE_SECS);
    let completed = p.finished || p.completion.is_some_and(|c| c >= 0.8);
    match (long_pause, completed) {
        (true, false) => -0.5,
        (true, true) => -0.15,
        (false, false) if p.listening_stopped => -0.3,
        _ => 0.0,
    }
}

/// How a play should count, before time decay: positive for plays that
/// were enjoyed, negative for skips.
#[must_use]
pub fn outcome(p: &Play, is_audio: bool) -> f32 {
    if is_audio {
        return (audio_outcome(p) + pause_penalty(p)).clamp(-1.0, 1.0);
    }
    if p.finished {
        return 1.0;
    }
    match p.completion {
        Some(c) if c >= 0.85 => 1.0,
        // Started and abandoned almost at once: a mild "not for me".
        Some(c) if c < 0.08 => -0.2,
        Some(_) => 0.5,
        None if p.skipped => -0.2,
        None => 0.6,
    }
}

/// A listen's outcome from how much of it played. Played through, with no
/// skip, is the success case.
fn audio_outcome(p: &Play) -> f32 {
    if p.finished {
        return 1.0;
    }
    match p.completion {
        _ if p.skipped && p.completion.is_none_or(|c| c < 0.8) => -1.0,
        Some(c) if c >= 0.8 => 1.0,
        Some(c) if c < 0.25 => -0.6,
        Some(_) => 0.4,
        None => 0.6,
    }
}

#[derive(Default)]
struct Acc {
    at: Option<DateTime<Utc>>,
    last: Option<DateTime<Utc>>,
    started: bool,
    max_pos: i64,
    duration: Option<i64>,
    finished: bool,
    skipped: bool,
    ended: bool,
}

impl Acc {
    fn take(&mut self, e: &EventInput) {
        self.at = Some(self.at.map_or(e.at, |a| a.min(e.at)));
        self.last = Some(self.last.map_or(e.at, |a| a.max(e.at)));
        if e.kind == EventKind::Start {
            self.started = true;
        }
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
        let ended = self.last.unwrap_or(at);
        // Only a session with its start and its end tells how long it was
        // paused; imported history is a single row.
        let timed = self.started && self.ended;
        let paused_secs = (timed && ended > at).then(|| {
            let wall = (ended - at).num_milliseconds() as f64 / 1000.0;
            (wall - self.max_pos as f64 / 10_000_000.0).max(0.0)
        });
        Some(Play {
            user,
            item,
            at,
            completion,
            finished: self.finished,
            skipped: self.skipped,
            ended,
            paused_secs,
            timed,
            listening_stopped: false,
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

/// Mark plays after which the listener stopped listening: unfinished
/// tracks with nothing played by the same user for [`LONG_PAUSE_SECS`]
/// afterwards. `plays` must be sorted by user then time, as [`plays`]
/// returns them; `is_audio` picks the plays this applies to.
pub fn mark_listening_breaks(plays: &mut [Play], is_audio: impl Fn(Ix) -> bool) {
    let gap = chrono::Duration::seconds(LONG_PAUSE_SECS as i64);
    for i in 0..plays.len() {
        if !is_audio(plays[i].item) {
            continue;
        }
        let next = plays[i + 1..]
            .iter()
            .take_while(|q| q.user == plays[i].user)
            .find(|q| is_audio(q.item))
            .map(|q| q.at);
        let p = &plays[i];
        // A single imported row has no real end to measure a break from.
        let unfinished = p.timed && !p.finished && p.completion.is_none_or(|c| c < 0.8);
        // The last listen of all isn't a break yet: the listener may be
        // mid-session right now.
        plays[i].listening_stopped = unfinished && next.is_some_and(|n| n - p.ended >= gap);
    }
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

    fn play(at_min: i64, played_secs: i64, ended_min: i64, completion: f32) -> Vec<EventInput> {
        let item = JfId::default();
        let session = format!("s{at_min}");
        let mut start = ev(item, Some(&session), EventKind::Start, 0, at_min * 60);
        start.duration_ticks = Some(200 * 10_000_000);
        let mut stop = ev(
            item,
            Some(&session),
            EventKind::Stop,
            played_secs * 10_000_000,
            ended_min * 60,
        );
        stop.duration_ticks = Some((played_secs as f32 / completion) as i64 * 10_000_000);
        vec![start, stop]
    }

    #[test]
    fn long_pauses_count_against_a_track() {
        let index = HashMap::from([(JfId::default(), 0)]);
        // Played 3 of 4 minutes straight through: fine.
        let p = plays(&play(0, 180, 3, 0.75), &index, |_| None);
        assert_eq!(pause_penalty(&p[0]), 0.0);
        // Paused half an hour, then stopped without finishing: walked away.
        let p = plays(&play(0, 60, 31, 0.25), &index, |_| None);
        assert!(p[0].paused_secs.unwrap() >= LONG_PAUSE_SECS);
        assert!((pause_penalty(&p[0]) + 0.5).abs() < 1e-6);
        // Paused half an hour, came back and finished: counts much less.
        let p = plays(&play(0, 200, 34, 1.0), &index, |_| None);
        assert!((pause_penalty(&p[0]) + 0.15).abs() < 1e-6);
        assert!(outcome(&p[0], true) > 0.8);
    }

    #[test]
    fn stopping_listening_after_an_unfinished_track_counts_against_it() {
        let index = HashMap::from([(JfId::default(), 0)]);
        let mut events = play(0, 60, 1, 0.3);
        events.extend(play(2, 200, 6, 1.0)); // next one a minute later
        events.extend(play(60, 200, 64, 1.0)); // then nothing for 54 minutes
        events.extend(play(90, 60, 91, 0.3)); // unfinished, then a break
        events.extend(play(200, 60, 201, 0.3)); // unfinished, last of all
        let mut p = plays(&events, &index, |_| None);
        mark_listening_breaks(&mut p, |_| true);
        let stopped: Vec<bool> = p.iter().map(|p| p.listening_stopped).collect();
        // Finished tracks before a break are the natural end of a session;
        // the very last listen may still be going on.
        assert_eq!(stopped, [false, false, false, true, false]);
    }

    #[test]
    fn imported_rows_never_count_as_a_break() {
        let item = JfId::new_random();
        let index = HashMap::from([(item, 0)]);
        // Unfinished imported listens an hour apart: the row's time is its
        // start, so there's no telling when listening stopped.
        let events = vec![
            ev(item, None, EventKind::Stop, 10, 0),
            ev(item, None, EventKind::Stop, 10, 3600),
            ev(item, None, EventKind::Stop, 10, 7200),
        ];
        let mut p = plays(&events, &index, |_| Some(100));
        mark_listening_breaks(&mut p, |_| true);
        assert!(p.iter().all(|p| !p.listening_stopped && !p.timed));
    }

    #[test]
    fn decay_halves() {
        let now = Utc.timestamp_opt(1_700_000_000, 0).unwrap();
        let then = now - chrono::Duration::days(30);
        assert!((decay(now, then, 30.0) - 0.5).abs() < 1e-4);
    }
}
