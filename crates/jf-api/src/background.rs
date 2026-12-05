//! Tells background work what the server is doing: who is watching, who
//! is listening, how many streams are being encoded (see
//! [`jf_core::background`]).

use std::collections::HashMap;
use std::time::Duration;

use jf_core::background::Activity;
use jf_core::id::JfId;
use jf_core::item::ItemKind;

use crate::state::AppState;

/// How often what's playing is looked at. A job gives way within this
/// (plus the chunk it's on, for jobs that can't drop one part way).
const EVERY: Duration = Duration::from_secs(2);

/// What's going on now.
pub(crate) async fn current_activity(s: &AppState, audio: &mut HashMap<JfId, bool>) -> Activity {
    let mut a = Activity {
        encoding: s.transcoder.jobs().len(),
        ..Activity::default()
    };
    for id in s.sessions.playing_now().await {
        let is_audio = match audio.get(&id) {
            Some(v) => *v,
            None => {
                let v = matches!(
                    s.db.item(id).await.ok().flatten().map(|i| i.kind),
                    Some(ItemKind::Audio)
                );
                audio.insert(id, v);
                v
            }
        };
        if is_audio {
            a.listening += 1;
        } else {
            a.watching += 1;
        }
    }
    a
}

/// Report activity every [`EVERY`], for as long as the server runs.
pub(crate) fn spawn_monitor(s: &AppState) {
    let s = s.clone();
    tokio::spawn(async move {
        let mut audio: HashMap<JfId, bool> = HashMap::new();
        let mut tick = tokio::time::interval(EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last = Activity::default();
        loop {
            tick.tick().await;
            if audio.len() > 4096 {
                audio.clear();
            }
            let a = current_activity(&s, &mut audio).await;
            if a != last {
                tracing::debug!(
                    watching = a.watching,
                    listening = a.listening,
                    encoding = a.encoding,
                    "playback activity"
                );
                last = a;
            }
            s.background.report(a);
        }
    });
}
