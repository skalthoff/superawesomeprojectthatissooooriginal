//! Ranking for the home screen's Continue Watching (`/UserItems/Resume`)
//! and Next Up (`/Shows/NextUp`) rows.
//!
//! Upstream lists every resume point and every started show, most recent
//! first, forever. After a few years of history both rows fill up with
//! things the user gave up on. Here each candidate gets a score that is a
//! product of a few plain factors, and each factor comes with a reason a
//! person can read (see `/HomeRows/Explain`):
//!
//! - **Recency**: halves every few weeks since it was last watched.
//! - **Momentum** (Next Up): episodes of the show watched in the last two
//!   weeks. A show being binged comes first.
//! - **New episode** (Next Up): the next episode arrived after the user
//!   caught up.
//! - **Progress** (Continue Watching): further in is likelier to be
//!   finished.
//! - **Habit**: how much more (or less) this show, or movies in general,
//!   get watched at this time of day on this kind of day (weekday or
//!   weekend) than the user's viewing overall.
//! - **Taste**: the recommendation model's affinity for the show or movie,
//!   when it has one; favourites get a small lift too.
//!
//! Some candidates are hidden instead (the resume point and history stay;
//! only the home row skips them): resume points barely started and left
//! weeks ago, ones the user has moved past (later episodes watched since),
//! anything untouched for months, and shows sampled for an episode or two
//! and dropped. Favourites never age out. Continue Watching keeps one
//! entry per show.
//!
//! Everything here is pure: the caller gathers the inputs.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use jf_core::id::JfId;

use crate::signals::decay;

/// Tuning knobs. Defaults were picked for a household server with years
/// of imported history.
#[derive(Debug, Clone)]
pub struct HomeParams {
    /// Continue Watching: score halves every this many days unwatched.
    pub resume_half_life_days: f64,
    /// Continue Watching: hidden after this many days untouched.
    pub resume_max_age_days: i64,
    /// Continue Watching: a resume point under this fraction ...
    pub resume_abandon_progress: f32,
    /// ... left this many days ago counts as abandoned.
    pub resume_abandon_days: i64,
    /// Continue Watching: hidden once this many other episodes of the show
    /// were watched after it.
    pub resume_moved_on_episodes: usize,
    /// Next Up: score halves every this many days since the show was last
    /// watched.
    pub next_up_half_life_days: f64,
    /// Next Up: hidden after this many days without an episode.
    pub next_up_max_age_days: i64,
    /// Next Up: a show with at most this many episodes ever watched ...
    pub sampled_episodes: usize,
    /// ... and none for this many days was tried and dropped.
    pub sampled_days: i64,
    /// Next Up: the window momentum counts episodes in.
    pub momentum_days: i64,
    /// Next Up: an episode added this recently, after the user's last
    /// watch, counts as new (and keeps a show from ageing out).
    pub new_episode_days: i64,
    /// Habit window either side of the current time of day, in minutes.
    pub habit_window_minutes: u16,
}

impl Default for HomeParams {
    /// Checked against kenmore's Playback Reporting history (19,199 plays,
    /// Jun 2025 to Dec 2026): 4 months keeps ~92% of resumes; 9 months
    /// keeps ~99.5% of returns to a show (6 months: 98%); 90 days covers
    /// the p90-p95 gap between episodes for a show just started.
    fn default() -> Self {
        Self {
            resume_half_life_days: 21.0,
            resume_max_age_days: 120,
            resume_abandon_progress: 0.2,
            resume_abandon_days: 28,
            resume_moved_on_episodes: 2,
            next_up_half_life_days: 30.0,
            next_up_max_age_days: 270,
            sampled_episodes: 2,
            sampled_days: 90,
            momentum_days: 14,
            new_episode_days: 30,
            habit_window_minutes: 120,
        }
    }
}

/// When something happened in the user's own week: the server's local
/// time, which the caller works out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    pub weekend: bool,
    /// Minutes since local midnight.
    pub minute: u16,
}

impl Slot {
    fn near(self, other: Self, window: u16) -> bool {
        let d = self.minute.abs_diff(other.minute);
        self.weekend == other.weekend && d.min(1440 - d.min(1440)) <= window
    }
}

/// What a watch belongs to, for habits and dedupe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Series(JfId),
    Movies,
    Other,
}

/// One past watch (a finished play, or a play stopped part way).
#[derive(Debug, Clone)]
pub struct Watch {
    pub item: JfId,
    pub group: Group,
    pub at: DateTime<Utc>,
    pub slot: Slot,
}

/// A user's viewing history, grouped for scoring.
#[derive(Debug, Default)]
pub struct Habits {
    by_group: HashMap<Group, Vec<Watch>>,
    all: Vec<Slot>,
}

impl Habits {
    /// Build from history in any order. The same item seen twice within
    /// three hours (a stop event and the saved user data of one play)
    /// counts once.
    #[must_use]
    pub fn new(mut history: Vec<Watch>) -> Self {
        history.sort_by(|a, b| a.item.cmp(&b.item).then(a.at.cmp(&b.at)));
        let mut out = Self::default();
        let mut last: Option<(JfId, DateTime<Utc>)> = None;
        for w in history {
            if let Some((i, t)) = last
                && i == w.item
                && (w.at - t).num_minutes() < 180
            {
                continue;
            }
            last = Some((w.item, w.at));
            out.all.push(w.slot);
            out.by_group.entry(w.group).or_default().push(w);
        }
        for v in out.by_group.values_mut() {
            v.sort_by_key(|w| w.at);
        }
        out
    }

    fn watches(&self, g: Group) -> &[Watch] {
        self.by_group.get(&g).map_or(&[], Vec::as_slice)
    }

    /// How much likelier this group is to be watched around `now` than the
    /// user's viewing overall (1.0 = no different), with a reason when it
    /// stands out.
    fn lift(&self, g: Group, now: Slot, window: u16) -> (f32, Option<String>) {
        let base_n = self.all.len();
        if base_n < 10 || g == Group::Other {
            return (1.0, None);
        }
        let base_k = self.all.iter().filter(|s| s.near(now, window)).count();
        if base_k == 0 {
            return (1.0, None);
        }
        let base = base_k as f32 / base_n as f32;
        let w = self.watches(g);
        let k = w.iter().filter(|w| w.slot.near(now, window)).count() as f32;
        // Few watches of the show: lean on the overall rate.
        let prior = 4.0;
        let share = (k + prior * base) / (w.len() as f32 + prior);
        let lift = (share / base).clamp(0.6, 1.6);
        let when = if now.weekend { "weekends" } else { "weekdays" };
        let what = if g == Group::Movies {
            "movies"
        } else {
            "this show"
        };
        let reason = if lift >= 1.15 {
            Some(format!(
                "you often watch {what} around this time on {when} (x{lift:.2})"
            ))
        } else if lift <= 0.85 {
            Some(format!(
                "you rarely watch {what} around this time on {when} (x{lift:.2})"
            ))
        } else {
            None
        };
        (lift, reason)
    }

    fn distinct_items(&self, g: Group, since: Option<DateTime<Utc>>) -> usize {
        self.watches(g)
            .iter()
            .filter(|w| since.is_none_or(|s| w.at >= s))
            .map(|w| w.item)
            .collect::<HashSet<_>>()
            .len()
    }
}

/// A resume point.
#[derive(Debug, Clone)]
pub struct ResumeCandidate {
    pub id: JfId,
    pub group: Group,
    pub last_played: Option<DateTime<Utc>>,
    /// 0 to 1.
    pub progress: f32,
    pub favorite: bool,
}

/// A show's next episode.
#[derive(Debug, Clone)]
pub struct NextUpCandidate {
    pub series: JfId,
    pub episode: JfId,
    /// The last time any episode of the show was watched.
    pub last_watched: DateTime<Utc>,
    /// When the next episode was added to the library.
    pub episode_added: Option<DateTime<Utc>>,
    /// Episodes of the show ever watched (all history, not just the
    /// window [`Habits`] covers).
    pub episodes_watched: usize,
    /// When the show itself was added. An episode added with the show (a
    /// first scan, an import) is never "new".
    pub series_added: Option<DateTime<Utc>>,
    pub favorite: bool,
}

/// A scored candidate. `id` is the item to show (the episode, for Next Up).
#[derive(Debug, Clone)]
pub struct Ranked {
    pub id: JfId,
    pub score: f32,
    pub shown: bool,
    pub reasons: Vec<String>,
}

/// Turns a taste affinity (about -2 to 3) into a gentle factor.
fn taste_factor(a: f32) -> (f32, Option<String>) {
    if a.abs() < 0.05 {
        return (1.0, None);
    }
    let f = (1.0 + 0.15 * a.clamp(-2.0, 2.0)).clamp(0.7, 1.3);
    let r = if a > 0.0 {
        format!("matches your taste (x{f:.2})")
    } else {
        format!("you've skipped or abandoned this before (x{f:.2})")
    };
    (f, Some(r))
}

fn days(now: DateTime<Utc>, t: DateTime<Utc>) -> i64 {
    (now - t).num_days().max(0)
}

fn finish(mut out: Vec<Ranked>) -> Vec<Ranked> {
    out.sort_by(|a, b| {
        b.shown
            .cmp(&a.shown)
            .then(b.score.total_cmp(&a.score))
            .then(a.id.cmp(&b.id))
    });
    out
}

/// Rank Continue Watching. Shown items come first, best first; hidden ones
/// follow with the reason they were hidden.
#[must_use]
pub fn rank_resume(
    cands: &[ResumeCandidate],
    habits: &Habits,
    taste: impl Fn(Group, JfId) -> f32,
    now: DateTime<Utc>,
    now_slot: Slot,
    p: &HomeParams,
) -> Vec<Ranked> {
    let mut out: Vec<Ranked> = Vec::with_capacity(cands.len());
    for c in cands {
        let mut reasons = Vec::new();
        let mut shown = true;
        let at = c.last_played.unwrap_or(DateTime::<Utc>::MIN_UTC);
        let age = days(now, at);
        let recency = c
            .last_played
            .map_or(0.01, |t| decay(now, t, p.resume_half_life_days));
        reasons.push(format!(
            "{} (x{recency:.2})",
            match c.last_played {
                Some(_) if age == 0 => "watched today".to_owned(),
                Some(_) => format!("last watched {age} days ago"),
                None => "never watched".to_owned(),
            }
        ));
        let progress = 0.75 + 0.5 * c.progress.clamp(0.0, 1.0);
        reasons.push(format!(
            "{:.0}% in (x{progress:.2})",
            c.progress.clamp(0.0, 1.0) * 100.0
        ));
        let (habit, why) = habits.lift(c.group, now_slot, p.habit_window_minutes);
        reasons.extend(why);
        let (t, why) = taste_factor(taste(c.group, c.id));
        reasons.extend(why);
        let fav = if c.favorite { 1.2 } else { 1.0 };
        if c.favorite {
            reasons.push("favourite (x1.20)".into());
        }
        if !c.favorite {
            if age > p.resume_max_age_days {
                shown = false;
                reasons.push(format!(
                    "hidden: untouched for over {} days",
                    p.resume_max_age_days
                ));
            } else if c.progress < p.resume_abandon_progress && age > p.resume_abandon_days {
                shown = false;
                reasons.push(format!(
                    "hidden: barely started and left over {} days ago",
                    p.resume_abandon_days
                ));
            }
        }
        if shown && let Group::Series(_) = c.group {
            let later = habits
                .watches(c.group)
                .iter()
                .filter(|w| w.item != c.id && w.at > at + chrono::Duration::hours(12))
                .map(|w| w.item)
                .collect::<HashSet<_>>()
                .len();
            if later >= p.resume_moved_on_episodes {
                shown = false;
                reasons.push(format!(
                    "hidden: {later} other episodes of the show watched since"
                ));
            }
        }
        out.push(Ranked {
            id: c.id,
            score: recency * progress * habit * t * fav,
            shown,
            reasons,
        });
    }
    // One entry per show: the best one.
    let mut out = finish(out);
    let group: HashMap<JfId, Group> = cands.iter().map(|c| (c.id, c.group)).collect();
    let mut seen = HashSet::new();
    for r in &mut out {
        let g = group.get(&r.id).copied().unwrap_or(Group::Other);
        if r.shown && matches!(g, Group::Series(_)) && !seen.insert(g) {
            r.shown = false;
            r.reasons
                .push("hidden: another episode of this show ranks higher".into());
        }
    }
    finish(out)
}

/// Rank Next Up. Shown items come first, best first; hidden ones follow
/// with the reason they were hidden.
#[must_use]
pub fn rank_next_up(
    cands: &[NextUpCandidate],
    habits: &Habits,
    taste: impl Fn(Group, JfId) -> f32,
    now: DateTime<Utc>,
    now_slot: Slot,
    p: &HomeParams,
) -> Vec<Ranked> {
    let mut out = Vec::with_capacity(cands.len());
    for c in cands {
        let g = Group::Series(c.series);
        let mut reasons = Vec::new();
        let mut shown = true;
        let age = days(now, c.last_watched);
        let recency = decay(now, c.last_watched, p.next_up_half_life_days);
        reasons.push(format!(
            "{} (x{recency:.2})",
            if age == 0 {
                "show watched today".to_owned()
            } else {
                format!("show last watched {age} days ago")
            }
        ));
        let recent = habits.distinct_items(g, Some(now - chrono::Duration::days(p.momentum_days)));
        let momentum = 1.0 + 0.25 * recent.min(6) as f32;
        if recent > 0 {
            reasons.push(format!(
                "{recent} episode{} in the last {} days (x{momentum:.2})",
                if recent == 1 { "" } else { "s" },
                p.momentum_days
            ));
        }
        let new_episode = c.episode_added.is_some_and(|a| {
            a > c.last_watched
                && days(now, a) <= p.new_episode_days
                && c.series_added.is_some_and(|s| (a - s).num_days() >= 7)
        });
        let fresh = if new_episode { 1.5 } else { 1.0 };
        if new_episode {
            reasons.push("new episode since you last watched (x1.50)".into());
        }
        let (habit, why) = habits.lift(g, now_slot, p.habit_window_minutes);
        reasons.extend(why);
        let (t, why) = taste_factor(taste(g, c.series));
        reasons.extend(why);
        let fav = if c.favorite { 1.2 } else { 1.0 };
        if c.favorite {
            reasons.push("favourite (x1.20)".into());
        }
        if !c.favorite && !new_episode {
            let watched = c.episodes_watched.max(habits.distinct_items(g, None));
            if age > p.next_up_max_age_days {
                shown = false;
                reasons.push(format!(
                    "hidden: no episode watched in over {} days",
                    p.next_up_max_age_days
                ));
            } else if watched <= p.sampled_episodes && age > p.sampled_days {
                shown = false;
                reasons.push(format!(
                    "hidden: tried {watched} episode{} and stopped over {} days ago",
                    if watched == 1 { "" } else { "s" },
                    p.sampled_days
                ));
            }
        }
        out.push(Ranked {
            id: c.episode,
            score: recency * momentum * fresh * habit * t * fav,
            shown,
            reasons,
        });
    }
    finish(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 4, 20, 0, 0).unwrap()
    }

    const EVENING: Slot = Slot {
        weekend: false,
        minute: 20 * 60,
    };
    const MORNING: Slot = Slot {
        weekend: false,
        minute: 8 * 60,
    };

    fn ago(d: i64) -> DateTime<Utc> {
        now() - chrono::Duration::days(d)
    }

    fn watch(item: JfId, group: Group, d: i64, slot: Slot) -> Watch {
        Watch {
            item,
            group,
            at: ago(d),
            slot,
        }
    }

    fn resume(group: Group, d: i64, progress: f32) -> ResumeCandidate {
        ResumeCandidate {
            id: JfId::new_random(),
            group,
            last_played: Some(ago(d)),
            progress,
            favorite: false,
        }
    }

    fn shown(r: &[Ranked]) -> Vec<JfId> {
        r.iter().filter(|r| r.shown).map(|r| r.id).collect()
    }

    fn none(_: Group, _: JfId) -> f32 {
        0.0
    }

    #[test]
    fn resume_decays_and_ages_out() {
        let fresh = resume(Group::Movies, 1, 0.5);
        let older = resume(Group::Movies, 30, 0.5);
        let stale = resume(Group::Movies, 400, 0.5);
        let abandoned = resume(Group::Movies, 40, 0.08);
        let mut fav = resume(Group::Movies, 400, 0.5);
        fav.favorite = true;
        let cands = [
            stale.clone(),
            older.clone(),
            fresh.clone(),
            abandoned.clone(),
            fav.clone(),
        ];
        let r = rank_resume(
            &cands,
            &Habits::default(),
            none,
            now(),
            EVENING,
            &HomeParams::default(),
        );
        assert_eq!(shown(&r), [fresh.id, older.id, fav.id]);
        let why = |id| r.iter().find(|r| r.id == id).unwrap().reasons.join("; ");
        assert!(why(stale.id).contains("untouched"), "{}", why(stale.id));
        assert!(why(abandoned.id).contains("barely started"));
    }

    #[test]
    fn resume_keeps_one_episode_per_show_and_drops_moved_on() {
        let show = Group::Series(JfId::new_random());
        let a = resume(show, 2, 0.5);
        let b = resume(show, 5, 0.5);
        let other = Group::Series(JfId::new_random());
        let left_behind = resume(other, 20, 0.5);
        let history = vec![
            watch(JfId::new_random(), other, 10, EVENING),
            watch(JfId::new_random(), other, 9, EVENING),
            watch(left_behind.id, other, 20, EVENING),
        ];
        let r = rank_resume(
            &[a.clone(), b.clone(), left_behind.clone()],
            &Habits::new(history),
            none,
            now(),
            EVENING,
            &HomeParams::default(),
        );
        assert_eq!(shown(&r), [a.id]);
        let why = |id| r.iter().find(|r| r.id == id).unwrap().reasons.join("; ");
        assert!(why(b.id).contains("ranks higher"));
        assert!(why(left_behind.id).contains("2 other episodes"));
    }

    fn next(series: JfId, d: i64) -> NextUpCandidate {
        NextUpCandidate {
            series,
            episode: JfId::new_random(),
            last_watched: ago(d),
            episode_added: None,
            series_added: Some(ago(1000)),
            episodes_watched: 0,
            favorite: false,
        }
    }

    #[test]
    fn next_up_prefers_binges_and_new_episodes_and_drops_samples() {
        let (binge, slow, sampled, caught_up, ancient) = (
            JfId::new_random(),
            JfId::new_random(),
            JfId::new_random(),
            JfId::new_random(),
            JfId::new_random(),
        );
        let mut history = Vec::new();
        for d in 1..6 {
            history.push(watch(JfId::new_random(), Group::Series(binge), d, EVENING));
        }
        for d in [3, 40, 80] {
            history.push(watch(JfId::new_random(), Group::Series(slow), d, EVENING));
        }
        history.push(watch(
            JfId::new_random(),
            Group::Series(sampled),
            120,
            EVENING,
        ));
        for d in [300, 301, 302] {
            history.push(watch(
                JfId::new_random(),
                Group::Series(caught_up),
                d,
                EVENING,
            ));
            history.push(watch(
                JfId::new_random(),
                Group::Series(ancient),
                d,
                EVENING,
            ));
        }
        let mut new_ep = next(caught_up, 300);
        new_ep.episode_added = Some(ago(2));
        // Added along with the show (an import): not new.
        let mut imported = next(ancient, 300);
        imported.episode_added = Some(ago(2));
        imported.series_added = Some(ago(2));
        let cands = [
            next(slow, 3),
            next(sampled, 120),
            imported,
            new_ep.clone(),
            next(binge, 1),
        ];
        let r = rank_next_up(
            &cands,
            &Habits::new(history),
            none,
            now(),
            EVENING,
            &HomeParams::default(),
        );
        let s = shown(&r);
        assert_eq!(s.len(), 3, "{r:#?}");
        assert_eq!(s[0], cands[4].episode, "binge first");
        assert_eq!(s[1], cands[0].episode);
        assert_eq!(s[2], new_ep.episode, "new episode keeps an old show");
        let why = |id| r.iter().find(|r| r.id == id).unwrap().reasons.join("; ");
        assert!(why(cands[1].episode).contains("tried 1 episode"));
        assert!(why(cands[2].episode).contains("no episode watched"));
    }

    #[test]
    fn long_history_is_not_a_sample() {
        let show = JfId::new_random();
        let h = Habits::new(vec![watch(
            JfId::new_random(),
            Group::Series(show),
            120,
            EVENING,
        )]);
        let mut c = next(show, 120);
        let p = HomeParams::default();
        assert!(!rank_next_up(&[c.clone()], &h, none, now(), EVENING, &p)[0].shown);
        // Seasons watched long before the history window.
        c.episodes_watched = 30;
        assert!(rank_next_up(&[c], &h, none, now(), EVENING, &p)[0].shown);
    }

    #[test]
    fn habits_lift_what_fits_the_time_of_day() {
        let (night_show, morning_show) = (JfId::new_random(), JfId::new_random());
        let mut history = Vec::new();
        for d in 1..12 {
            history.push(watch(
                JfId::new_random(),
                Group::Series(night_show),
                d,
                EVENING,
            ));
            history.push(watch(
                JfId::new_random(),
                Group::Series(morning_show),
                d,
                MORNING,
            ));
        }
        let h = Habits::new(history);
        let cands = [next(morning_show, 1), next(night_show, 1)];
        let p = HomeParams::default();
        let evening = rank_next_up(&cands, &h, none, now(), EVENING, &p);
        assert_eq!(evening[0].id, cands[1].episode);
        assert!(evening[0].reasons.iter().any(|r| r.contains("often watch")));
        let morning = rank_next_up(&cands, &h, none, now(), MORNING, &p);
        assert_eq!(morning[0].id, cands[0].episode);
    }

    #[test]
    fn duplicate_history_rows_count_once() {
        let item = JfId::new_random();
        let g = Group::Series(JfId::new_random());
        let h = Habits::new(vec![
            watch(item, g, 1, EVENING),
            Watch {
                at: ago(1) + chrono::Duration::minutes(30),
                ..watch(item, g, 1, EVENING)
            },
        ]);
        assert_eq!(h.watches(g).len(), 1);
    }

    #[test]
    fn slots_wrap_midnight() {
        let late = Slot {
            weekend: true,
            minute: 23 * 60 + 30,
        };
        let early = Slot {
            weekend: true,
            minute: 30,
        };
        assert!(late.near(early, 120));
        assert!(!late.near(
            Slot {
                weekend: false,
                ..early
            },
            120
        ));
    }
}
