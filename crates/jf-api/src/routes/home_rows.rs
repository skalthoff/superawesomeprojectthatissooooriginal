//! Smarter Continue Watching and Next Up (see `jf_recommend::home`), and
//! `GET /HomeRows/Explain`, which shows why each candidate ranks where it
//! does.
//!
//! On by default; `EnableSmartHomeRows: false` in the server configuration
//! (`POST /System/Configuration`) brings back upstream's plain
//! most-recent-first lists.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Datelike, Local, Timelike, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_db::{Item, ItemQuery};
use jf_recommend::Model;
use jf_recommend::home::{
    Group, Habits, HomeParams, NextUpCandidate, Ranked, ResumeCandidate, Slot, Watch, rank_next_up,
    rank_resume,
};
use serde_json::{Value, json};

use crate::auth::Authed;
use crate::error::ApiResult;
use crate::query::Q;
use crate::routes::items::viewer;
use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/homerows/explain", get(explain))
}

/// The server configuration switch.
pub(crate) const SETTING: &str = "EnableSmartHomeRows";

/// How far back history is read for habits and momentum.
const HISTORY_DAYS: i64 = 400;

pub(crate) async fn enabled(state: &AppState) -> bool {
    state
        .db
        .config_document("server")
        .await
        .ok()
        .flatten()
        .and_then(|v| v.get(SETTING).and_then(Value::as_bool))
        .unwrap_or(true)
}

/// Server configuration key naming the time zone habits are read in (an
/// IANA name such as `America/Los_Angeles`). Unset: the container's `TZ`.
pub(crate) const TZ_SETTING: &str = "HomeRowsTimeZone";

/// Where `t` falls in the user's week, in `tz` or else the server's local
/// time.
fn slot(t: DateTime<Utc>, tz: Option<chrono_tz::Tz>) -> Slot {
    let (weekday, hour, minute) = match tz {
        Some(z) => {
            let l = t.with_timezone(&z);
            (l.weekday(), l.hour(), l.minute())
        }
        None => {
            let l = t.with_timezone(&Local);
            (l.weekday(), l.hour(), l.minute())
        }
    };
    Slot {
        weekend: weekday.number_from_monday() >= 6,
        minute: u16::try_from(hour * 60 + minute).unwrap_or(0),
    }
}

async fn time_zone(state: &AppState) -> Option<chrono_tz::Tz> {
    let doc = state.db.config_document("server").await.ok().flatten()?;
    let name = doc.get(TZ_SETTING)?.as_str()?.trim();
    match name.parse() {
        Ok(z) => Some(z),
        Err(_) => {
            if !name.is_empty() {
                tracing::warn!(name, "unknown {TZ_SETTING}; using the server's time zone");
            }
            None
        }
    }
}

fn group(series: Option<JfId>, is_movie: bool) -> Group {
    match (series, is_movie) {
        (Some(s), _) => Group::Series(s),
        (None, true) => Group::Movies,
        (None, false) => Group::Other,
    }
}

/// What ranking needs about one user, gathered once per request.
pub(crate) struct Ctx {
    user: JfId,
    habits: Habits,
    now: DateTime<Utc>,
    tz: Option<chrono_tz::Tz>,
    model: Option<Arc<Model>>,
    params: HomeParams,
}

impl Ctx {
    pub(crate) async fn load(state: &AppState, user: JfId) -> ApiResult<Self> {
        let now = Utc::now();
        let tz = time_zone(state).await;
        let rows = state
            .db
            .watch_history(user, now - chrono::Duration::days(HISTORY_DAYS))
            .await?;
        let habits = Habits::new(
            rows.into_iter()
                .map(|r| Watch {
                    item: r.item,
                    group: group(r.series, r.is_movie),
                    at: r.at,
                    slot: slot(r.at, tz),
                })
                .collect(),
        );
        Ok(Self {
            user,
            habits,
            now,
            tz,
            // Never wait for a model build on the home screen.
            model: state.recommender.built(),
            params: HomeParams::default(),
        })
    }

    fn taste(&self) -> impl Fn(Group, JfId) -> f32 + '_ {
        move |g, id| {
            let Some(m) = &self.model else { return 0.0 };
            match g {
                Group::Series(s) => m.user_affinity(self.user, s),
                _ => m.user_affinity(self.user, id),
            }
        }
    }

    /// Rank resume points (`items` from the resume query, any order).
    pub(crate) async fn resume(&self, state: &AppState, items: &[Item]) -> ApiResult<Vec<Ranked>> {
        let ids: Vec<JfId> = items.iter().map(|i| i.id).collect();
        let data = state.db.user_data(self.user, &ids).await?;
        let cands: Vec<ResumeCandidate> = items
            .iter()
            .map(|i| {
                let d = data.get(&i.id).cloned().unwrap_or_default();
                let progress = match i.run_time_ticks {
                    Some(rt) if rt > 0 => (d.playback_position_ticks as f64 / rt as f64) as f32,
                    _ => 0.5,
                };
                ResumeCandidate {
                    id: i.id,
                    group: group(
                        i.series_id.filter(|_| i.kind == ItemKind::Episode),
                        i.kind == ItemKind::Movie,
                    ),
                    last_played: d.last_played_at,
                    progress,
                    favorite: d.is_favorite,
                }
            })
            .collect();
        Ok(rank_resume(
            &cands,
            &self.habits,
            self.taste(),
            self.now,
            slot(self.now, self.tz),
            &self.params,
        ))
    }

    /// Rank next episodes: `(series, episode, show last watched)`.
    pub(crate) async fn next_up(
        &self,
        state: &AppState,
        next: &[(JfId, JfId, DateTime<Utc>)],
    ) -> ApiResult<Vec<Ranked>> {
        // An empty id list would mean "every item".
        if next.is_empty() {
            return Ok(Vec::new());
        }
        let (eps, _) = state
            .db
            .query_items(&ItemQuery {
                ids: next.iter().flat_map(|n| [n.0, n.1]).collect(),
                ..ItemQuery::default()
            })
            .await?;
        let added: HashMap<JfId, DateTime<Utc>> =
            eps.iter().map(|e| (e.id, e.created_at)).collect();
        let series: Vec<JfId> = next.iter().map(|n| n.0).collect();
        let favs = state.db.user_data(self.user, &series).await?;
        let watched = state.db.played_episode_counts(self.user).await?;
        let cands: Vec<NextUpCandidate> = next
            .iter()
            .map(|&(s, e, t)| NextUpCandidate {
                series: s,
                episode: e,
                last_watched: t,
                episode_added: added.get(&e).copied(),
                series_added: added.get(&s).copied(),
                episodes_watched: watched.get(&s).copied().unwrap_or(0),
                favorite: favs.get(&s).is_some_and(|d| d.is_favorite),
            })
            .collect();
        Ok(rank_next_up(
            &cands,
            &self.habits,
            self.taste(),
            self.now,
            slot(self.now, self.tz),
            &self.params,
        ))
    }
}

/// Items by id; none for no ids (an empty id list would mean "every item").
async fn by_ids(state: &AppState, ids: Vec<JfId>) -> ApiResult<Vec<Item>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(state
        .db
        .query_items(&ItemQuery {
            ids,
            ..ItemQuery::default()
        })
        .await?
        .0)
}

fn explained(r: &[Ranked], names: &HashMap<JfId, String>) -> Value {
    Value::Array(
        r.iter()
            .map(|r| {
                json!({
                    "Id": r.id.to_n(),
                    "Name": names.get(&r.id).cloned().unwrap_or_default(),
                    "Shown": r.shown,
                    "Score": (f64::from(r.score) * 1000.0).round() / 1000.0,
                    "Reasons": r.reasons,
                })
            })
            .collect(),
    )
}

/// `GET /HomeRows/Explain?UserId=`: both rows as ranked now, hidden
/// candidates included, with the reasons.
async fn explain(State(state): State<AppState>, auth: Authed, q: Q) -> ApiResult<Json<Value>> {
    let v = viewer(&auth, q.id("UserId")?)?;
    let Some(user) = v.user else {
        return Ok(Json(json!({ "Resume": [], "NextUp": [] })));
    };
    let ctx = Ctx::load(&state, user).await?;
    let (resume_items, _) = state
        .db
        .query_items(&ItemQuery {
            recursive: true,
            include_kinds: vec![ItemKind::Movie, ItemKind::Episode, ItemKind::Video],
            library_ids: v.libraries.clone(),
            user_id: Some(user),
            is_resumable: true,
            ..ItemQuery::default()
        })
        .await?;
    let resume = ctx.resume(&state, &resume_items).await?;
    let next =
        crate::routes::items::next_up_candidates(&state, &v, user, None, None, false).await?;
    let next_up = ctx.next_up(&state, &next).await?;
    let ids: Vec<JfId> = next_up.iter().map(|r| r.id).collect();
    let eps = by_ids(&state, ids).await?;
    let series_ids: Vec<JfId> = eps
        .iter()
        .chain(resume_items.iter())
        .filter_map(|e| e.series_id)
        .collect();
    let series = by_ids(&state, series_ids).await?;
    let series_name: HashMap<JfId, &str> = series.iter().map(|s| (s.id, s.name.as_str())).collect();
    let label = |i: &Item| match i.series_id.and_then(|s| series_name.get(&s)) {
        Some(s) => format!(
            "{s} S{:02}E{:02} {}",
            i.parent_index_number.unwrap_or(0),
            i.index_number.unwrap_or(0),
            i.name
        ),
        None => i.name.clone(),
    };
    let mut names: HashMap<JfId, String> = HashMap::new();
    for i in resume_items.iter().chain(eps.iter()) {
        names.insert(i.id, label(i));
    }
    Ok(Json(json!({
        "Enabled": enabled(&state).await,
        "Resume": explained(&resume, &names),
        "NextUp": explained(&next_up, &names),
    })))
}
