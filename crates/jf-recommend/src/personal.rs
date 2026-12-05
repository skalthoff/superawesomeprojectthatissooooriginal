//! Personal mixes, refreshed daily and saved as playlists: the music app
//! equivalent of a streaming service's "My Mix", "Daily Discovery" and
//! "New Arrivals".
//!
//! - **My Mix 1..n**: the listener's liked artists split into corners of
//!   their taste (each corner a seed artist and the liked artists closest
//!   to it), each grown into a mix of favourites and nearby tracks. A track
//!   appears in one mix only.
//! - **Daily Discovery**: tracks the listener has never played, mostly by
//!   artists near the ones they love, at most two per artist.
//! - **New Arrivals**: albums added to the library recently by artists the
//!   listener plays or ones close to them, two tracks each.
//!
//! The nonce should change once a day so the mixes are stable within a day
//! and rotate between days.

use std::collections::{HashMap, HashSet};

use jf_core::id::JfId;
use jf_core::item::ItemKind;

use crate::mix::{Rng, Seeds};
use crate::model::{Model, Taste, key};
use crate::query::Scope;
use crate::signals::Ix;
use crate::sparse::{dot, top_k};

/// Tracks shorter than this are skits and interludes.
const MIN_TRACK_TICKS: i64 = 40 * 10_000_000;
/// Longer than this is a DJ mix or a live set.
const LONG_TRACK_TICKS: i64 = 15 * 60 * 10_000_000;
/// Best-liked tracks whose sound neighbours become discovery probes.
const PROBE_SEEDS: usize = 40;
/// Neighbours taken per liked track.
const PROBES_PER_SEED: usize = 15;
/// How much sounding like a loved track adds to a discovery candidate.
/// A probe has no artist score, so this has to carry it.
const SOUND_PROBE_WEIGHT: f32 = 0.6;

/// Which personal mix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PersonalMixKind {
    /// "My Mix n", numbered from 1.
    MyMix(u8),
    DailyDiscovery,
    NewArrivals,
}

impl PersonalMixKind {
    /// A stable key for storing which playlist holds this mix.
    #[must_use]
    pub fn slot(self) -> String {
        match self {
            Self::MyMix(n) => format!("my-mix-{n}"),
            Self::DailyDiscovery => "daily-discovery".into(),
            Self::NewArrivals => "new-arrivals".into(),
        }
    }

    /// The playlist name for this mix; My Mixes name their leading artists.
    #[must_use]
    pub fn title(self, artists: &[String]) -> String {
        match self {
            Self::MyMix(n) if artists.is_empty() => format!("My Mix {n}"),
            Self::MyMix(n) => format!("My Mix {n} \u{b7} {}", artists.join(", ")),
            Self::DailyDiscovery => "My Daily Discovery".into(),
            Self::NewArrivals => "My New Arrivals".into(),
        }
    }
}

/// One generated mix.
#[derive(Debug, Clone)]
pub struct PersonalMix {
    pub kind: PersonalMixKind,
    /// The artists the mix is built around, most liked first (My Mix only).
    pub artists: Vec<String>,
    pub tracks: Vec<JfId>,
}

impl PersonalMix {
    #[must_use]
    pub fn title(&self) -> String {
        self.kind.title(&self.artists)
    }
}

/// Sizes and windows.
#[derive(Debug, Clone)]
pub struct PersonalMixOptions {
    pub my_mixes: usize,
    pub my_mix_len: usize,
    pub discovery_len: usize,
    pub new_arrivals_days: i64,
    pub new_arrivals_len: usize,
}

impl Default for PersonalMixOptions {
    fn default() -> Self {
        Self {
            my_mixes: 6,
            my_mix_len: 50,
            discovery_len: 25,
            new_arrivals_days: 30,
            new_arrivals_len: 40,
        }
    }
}

/// Liked artists needed before My Mixes are made.
const MIN_LIKED_ARTISTS: usize = 3;
/// Two seeds closer than this are the same corner of taste.
const SAME_CORNER: f32 = 0.45;

impl Model {
    /// Users with any music taste, for the daily job.
    #[must_use]
    pub fn music_listeners(&self) -> Vec<JfId> {
        let mut out: Vec<JfId> = self
            .users
            .iter()
            .filter(|(_, t)| t.artist_affinity.values().any(|&a| a > 0.0))
            .map(|(&u, _)| u)
            .collect();
        out.sort();
        out
    }

    /// How alike two artists are: tags and metadata, plus being heard together.
    fn artist_sim(&self, a: u32, b: u32) -> f32 {
        if a == b {
            return 1.0;
        }
        let content = dot(
            &self.artist_content[a as usize],
            &self.artist_content[b as usize],
        );
        let collab = self.artist_collab[a as usize]
            .iter()
            .find(|&&(x, _)| x == b)
            .map_or(0.0, |&(_, s)| s);
        (0.6 * content + collab).min(1.0)
    }

    /// The user's liked artists, most liked first, with affinity scaled to 0..1.
    fn liked_artists(&self, t: &Taste, n: usize) -> Vec<(u32, f32)> {
        let list: Vec<(u32, f32)> = t
            .artist_affinity
            .iter()
            .filter(|&(&a, &x)| x > 0.0 && !self.artists[a as usize].tracks.is_empty())
            .map(|(&a, &x)| (a, x))
            .collect();
        let list = top_k(list, n);
        let max = list.first().map_or(1.0, |x| x.1.max(1e-6));
        list.into_iter().map(|(a, x)| (a, x / max)).collect()
    }

    fn playable(&self, c: Ix, scope: &Scope<'_>) -> bool {
        let n = &self.nodes[c as usize];
        n.kind == ItemKind::Audio
            && self.visible(c, scope)
            && !n.runtime.is_some_and(|r| r < MIN_TRACK_TICKS)
    }

    /// Every personal mix for `user`. Mixes with nothing in them are left out.
    #[must_use]
    pub fn personal_mixes(
        &self,
        user: JfId,
        scope: &Scope<'_>,
        opts: &PersonalMixOptions,
        nonce: u64,
    ) -> Vec<PersonalMix> {
        let scope = Scope {
            user: Some(user),
            ..*scope
        };
        let Some(t) = self.taste(Some(user)) else {
            return Vec::new();
        };
        let mut out = self.my_mixes(t, &scope, opts, nonce);
        let discovery = self.daily_discovery(t, &scope, opts.discovery_len, nonce);
        if !discovery.is_empty() {
            out.push(PersonalMix {
                kind: PersonalMixKind::DailyDiscovery,
                artists: Vec::new(),
                tracks: discovery,
            });
        }
        let arrivals = self.new_arrivals(t, &scope, opts, nonce);
        if !arrivals.is_empty() {
            out.push(PersonalMix {
                kind: PersonalMixKind::NewArrivals,
                artists: Vec::new(),
                tracks: arrivals,
            });
        }
        out
    }

    /// Split liked artists into corners of taste: seeds picked far apart
    /// (weighted by how liked they are), every other liked artist joining
    /// its closest seed.
    pub(crate) fn taste_corners(&self, liked: &[(u32, f32)], k: usize) -> Vec<Vec<(u32, f32)>> {
        if liked.len() < MIN_LIKED_ARTISTS || k == 0 {
            return Vec::new();
        }
        let mut seeds: Vec<u32> = vec![liked[0].0];
        let pool = &liked[..liked.len().min(40)];
        while seeds.len() < k {
            let best = pool
                .iter()
                .filter(|(a, _)| !seeds.contains(a))
                .map(|&(a, w)| {
                    let near = seeds
                        .iter()
                        .map(|&s| self.artist_sim(a, s))
                        .fold(0.0, f32::max);
                    (a, near, w * (1.0 - near))
                })
                .filter(|&(_, near, _)| near < SAME_CORNER)
                .max_by(|x, y| x.2.total_cmp(&y.2).then(y.0.cmp(&x.0)));
            match best {
                Some((a, _, _)) => seeds.push(a),
                None => break,
            }
        }
        let mut corners: Vec<Vec<(u32, f32)>> = vec![Vec::new(); seeds.len()];
        for &(a, w) in liked {
            if let Some(x) = seeds.iter().position(|&s| s == a) {
                corners[x].push((a, w));
                continue;
            }
            let (x, sim) = seeds
                .iter()
                .enumerate()
                .map(|(x, &s)| (x, self.artist_sim(a, s)))
                .max_by(|p, q| p.1.total_cmp(&q.1).then(q.0.cmp(&p.0)))
                .unwrap_or((0, 0.0));
            if sim > 0.05 {
                corners[x].push((a, w));
            }
        }
        // A corner of one barely liked artist isn't a mix.
        corners.retain(|c| c.len() >= 2 || c.first().is_some_and(|&(_, w)| w > 0.3));
        corners.sort_by(|p, q| {
            let sp: f32 = p.iter().map(|x| x.1).sum();
            let sq: f32 = q.iter().map(|x| x.1).sum();
            sq.total_cmp(&sp)
        });
        corners
    }

    fn my_mixes(
        &self,
        t: &Taste,
        scope: &Scope<'_>,
        opts: &PersonalMixOptions,
        nonce: u64,
    ) -> Vec<PersonalMix> {
        let liked = self.liked_artists(t, 80);
        let corners = self.taste_corners(&liked, opts.my_mixes);
        let mut used: HashSet<Ix> = HashSet::new();
        let mut out = Vec::new();
        for corner in corners {
            let artists: Vec<u32> = corner.iter().take(8).map(|&(a, _)| a).collect();
            // The listener's own favourites by these artists seed the mix.
            let mut own: Vec<(Ix, f32)> = artists
                .iter()
                .flat_map(|&a| self.artists[a as usize].tracks.iter().copied())
                .filter(|&c| !used.contains(&c) && self.playable(c, scope))
                .filter_map(|c| t.affinity.get(&c).filter(|&&x| x > 0.0).map(|&x| (c, x)))
                .collect();
            own.sort_by(|p, q| q.1.total_cmp(&p.1).then(p.0.cmp(&q.0)));
            let seeds = Seeds {
                tracks: own.into_iter().take(12).map(|(c, _)| c).collect(),
                artists: artists.clone(),
                genre: None,
            };
            let n = out.len() as u8 + 1;
            let tracks = self.grow_mix(
                &seeds,
                &[],
                scope,
                opts.my_mix_len,
                nonce ^ u64::from(n).wrapping_mul(0x9E37_79B9),
                &used,
            );
            if tracks.len() < opts.my_mix_len.min(10) {
                continue;
            }
            used.extend(tracks.iter().copied());
            out.push(PersonalMix {
                kind: PersonalMixKind::MyMix(n),
                artists: artists
                    .iter()
                    .take(3)
                    .map(|&a| self.artists[a as usize].name.clone())
                    .collect(),
                tracks: tracks
                    .into_iter()
                    .map(|i| self.nodes[i as usize].id)
                    .collect(),
            });
        }
        out
    }

    /// Never-played tracks that fit the listener: mostly artists near the
    /// ones they love, some unheard tracks by loved artists.
    fn daily_discovery(&self, t: &Taste, scope: &Scope<'_>, limit: usize, nonce: u64) -> Vec<JfId> {
        if limit == 0 {
            return Vec::new();
        }
        let liked = self.liked_artists(t, 30);
        if liked.is_empty() {
            return Vec::new();
        }
        let liked_ids: Vec<u32> = liked.iter().map(|&(a, _)| a).collect();
        let mut artist_score: HashMap<u32, f32> = HashMap::new();
        for (a, s) in self.similar_artists(&liked_ids, 3).into_iter().take(80) {
            // New to the listener scores higher than more of the same.
            let known = t.artist_affinity.get(&a).copied().unwrap_or(0.0);
            if known < -0.2 {
                continue;
            }
            let novelty = if known > 0.0 { 0.6 } else { 1.0 };
            artist_score.insert(a, s.min(1.0) * novelty);
        }
        for &(a, w) in &liked {
            artist_score.entry(a).or_insert(0.4 * w);
        }
        let profile = self.profile(t, &[ItemKind::Audio]);
        // The same song on another album (a compilation, a remaster) isn't new.
        let heard: HashSet<(u32, String)> = t
            .last_played
            .keys()
            .chain(t.affinity.keys())
            .filter_map(|&c| {
                let n = &self.nodes[c as usize];
                (n.kind == ItemKind::Audio)
                    .then(|| n.artists.first().map(|&a| (a, key(&n.name))))
                    .flatten()
            })
            .collect();
        // Bold probes: tracks that sound like what the listener loves, by
        // artists they've never played, wherever they sit in the library.
        let mut sound_near: HashMap<Ix, f32> = HashMap::new();
        if !self.sound.is_empty() {
            let mut loved: Vec<(Ix, f32)> = t
                .affinity
                .iter()
                // Only analysed tracks can lead to probes; spend the budget on them.
                .filter(|&(&c, &a)| a > 0.0 && self.sound.vec(c).is_some())
                .map(|(&c, &a)| (c, a))
                .collect();
            loved.sort_by(|p, q| q.1.total_cmp(&p.1).then(p.0.cmp(&q.0)));
            loved.truncate(PROBE_SEEDS);
            let fresh = |c: Ix| {
                self.nodes[c as usize]
                    .artists
                    .iter()
                    .all(|a| t.artist_affinity.get(a).is_none_or(|&x| x.abs() < 0.05))
            };
            for &(seed, _) in &loved {
                let Some(q) = self.sound.vec(seed).map(<[f32]>::to_vec) else {
                    continue;
                };
                for (c, sim) in self.sound.nearest(&q, PROBES_PER_SEED, |c| {
                    c != seed && fresh(c) && self.playable(c, scope)
                }) {
                    let e = sound_near.entry(c).or_insert(0.0);
                    *e = e.max(sim);
                }
            }
        }
        let mut rng = Rng(nonce ^ 0xD15C_0FE2);
        let mut scored: Vec<(Ix, f32)> = Vec::new();
        // Every candidate with its artist score; sound probes come in at 0.
        let mut cands: HashMap<Ix, f32> = HashMap::new();
        for (&a, &as_) in &artist_score {
            for &c in &self.artists[a as usize].tracks {
                let e = cands.entry(c).or_insert(0.0);
                *e = e.max(as_);
            }
        }
        for &c in sound_near.keys() {
            cands.entry(c).or_insert(0.0);
        }
        // In a fixed order, so the day's random draws land on the same
        // tracks every time the mix is built.
        let mut cands: Vec<(Ix, f32)> = cands.into_iter().collect();
        cands.sort_unstable_by_key(|&(c, _)| c);
        {
            for &(c, as_) in &cands {
                if !self.playable(c, scope)
                    || t.played.contains(&c)
                    || t.last_played.contains_key(&c)
                    || t.affinity.contains_key(&c)
                {
                    continue;
                }
                let n = &self.nodes[c as usize];
                if n.artists
                    .first()
                    .is_some_and(|&a| heard.contains(&(a, key(&n.name))))
                {
                    continue;
                }
                let mut s = 0.45 * as_
                    + 0.35 * dot(&profile, &self.content[c as usize])
                    + 0.1 * self.popularity[c as usize]
                    // A new artist's best-known songs are the gentlest
                    // way in: discovery succeeds when nothing is skipped.
                    + 0.15 * self.world_popularity[c as usize]
                    + SOUND_PROBE_WEIGHT * sound_near.get(&c).copied().unwrap_or(0.0).max(0.0)
                    + 0.3 * rng.next();
                if n.runtime.is_some_and(|r| r > LONG_TRACK_TICKS) {
                    s *= 0.5;
                }
                scored.push((c, s));
            }
        }
        scored.sort_by(|p, q| q.1.total_cmp(&p.1).then(p.0.cmp(&q.0)));
        self.sequence(&[], scored, &[], limit)
            .into_iter()
            .map(|i| self.nodes[i as usize].id)
            .collect()
    }

    /// Albums added lately by artists the listener plays or ones near them,
    /// best fit first, two tracks each.
    fn new_arrivals(
        &self,
        t: &Taste,
        scope: &Scope<'_>,
        opts: &PersonalMixOptions,
        nonce: u64,
    ) -> Vec<JfId> {
        if opts.new_arrivals_len == 0 {
            return Vec::new();
        }
        let since = self.now - chrono::Duration::days(opts.new_arrivals_days);
        let mut album_tracks: HashMap<Ix, Vec<Ix>> = HashMap::new();
        for &c in self
            .of_kind
            .get(&ItemKind::Audio)
            .map_or(&[][..], Vec::as_slice)
        {
            let n = &self.nodes[c as usize];
            if let Some(al) = n.album
                && self.nodes[al as usize].created_at >= since
                && self.playable(c, scope)
                && self.affinity(Some(t), c) > -0.3
            {
                album_tracks.entry(al).or_default().push(c);
            }
        }
        if album_tracks.is_empty() {
            return Vec::new();
        }
        let liked = self.liked_artists(t, 30);
        let liked_ids: Vec<u32> = liked.iter().map(|&(a, _)| a).collect();
        let mut artist_score: HashMap<u32, f32> = liked.iter().copied().collect();
        for (a, s) in self.similar_artists(&liked_ids, 1).into_iter().take(150) {
            let e = artist_score.entry(a).or_insert(0.0);
            *e = e.max(0.7 * s.min(1.0));
        }
        let mut albums: Vec<(Ix, f32)> = album_tracks
            .iter()
            .filter_map(|(&al, tracks)| {
                let artists = if self.nodes[al as usize].artists.is_empty() {
                    &self.nodes[tracks[0] as usize].artists
                } else {
                    &self.nodes[al as usize].artists
                };
                let s = artists
                    .iter()
                    .filter_map(|a| artist_score.get(a))
                    .copied()
                    .fold(0.0, f32::max);
                (s > 0.15).then_some((al, s))
            })
            .collect();
        albums.sort_by(|p, q| {
            q.1.total_cmp(&p.1)
                .then(
                    self.nodes[q.0 as usize]
                        .created_at
                        .cmp(&self.nodes[p.0 as usize].created_at),
                )
                .then(p.0.cmp(&q.0))
        });
        let mut rng = Rng(nonce ^ 0x0A77_1BA1);
        let mut out = Vec::new();
        for (al, _) in albums {
            let mut tracks: Vec<(Ix, f32)> = album_tracks[&al]
                .iter()
                .map(|&c| (c, self.popularity[c as usize] + 0.5 * rng.next()))
                .collect();
            tracks.sort_by(|p, q| q.1.total_cmp(&p.1).then(p.0.cmp(&q.0)));
            for (c, _) in tracks.into_iter().take(2) {
                if out.len() < opts.new_arrivals_len {
                    out.push(self.nodes[c as usize].id);
                }
            }
            if out.len() >= opts.new_arrivals_len {
                break;
            }
        }
        out
    }
}
