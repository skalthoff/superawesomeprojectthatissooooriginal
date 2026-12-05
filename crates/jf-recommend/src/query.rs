//! Similar items, suggestions and the movie recommendation rows.

use std::collections::{HashMap, HashSet};

use jf_core::id::JfId;
use jf_core::item::ItemKind;

use crate::model::{Model, Taste, key};
use crate::signals::Ix;

/// How much worldwide co-listening (ListenBrainz) counts toward two
/// artists being alike, next to 0.8 for this server's own listeners.
pub(crate) const WORLD_ARTIST_WEIGHT: f32 = 0.7;
use crate::sparse::{SparseVec, cosine, dot, normalize, top_k, weighted_sum};

/// Who is asking and what they may see.
#[derive(Debug, Clone, Copy, Default)]
pub struct Scope<'a> {
    /// Personalise for this user (and leave out what they dislike).
    pub user: Option<JfId>,
    /// Only items in these libraries; `None` means all.
    pub libraries: Option<&'a [JfId]>,
}

/// Why a row of movie recommendations was made, as Jellyfin's
/// `RecommendationType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecommendationKind {
    SimilarToRecentlyPlayed,
    SimilarToLikedItem,
    HasDirectorFromRecentlyPlayed,
    HasActorFromRecentlyPlayed,
    HasLikedDirector,
    HasLikedActor,
}

impl RecommendationKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SimilarToRecentlyPlayed => "SimilarToRecentlyPlayed",
            Self::SimilarToLikedItem => "SimilarToLikedItem",
            Self::HasDirectorFromRecentlyPlayed => "HasDirectorFromRecentlyPlayed",
            Self::HasActorFromRecentlyPlayed => "HasActorFromRecentlyPlayed",
            Self::HasLikedDirector => "HasLikedDirector",
            Self::HasLikedActor => "HasLikedActor",
        }
    }

    /// Whether the baseline is a person rather than a movie.
    #[must_use]
    pub const fn is_person(self) -> bool {
        !matches!(
            self,
            Self::SimilarToRecentlyPlayed | Self::SimilarToLikedItem
        )
    }
}

/// One row of movie recommendations.
#[derive(Debug, Clone)]
pub struct Category {
    pub kind: RecommendationKind,
    /// The movie or person the row is built around.
    pub baseline_name: String,
    /// The baseline movie, for movie-based rows.
    pub baseline_id: Option<JfId>,
    pub items: Vec<JfId>,
}

impl Model {
    pub(crate) fn visible(&self, i: Ix, scope: &Scope<'_>) -> bool {
        match (scope.libraries, self.nodes[i as usize].library) {
            (Some(libs), Some(l)) => libs.contains(&l),
            _ => true,
        }
    }

    pub(crate) fn taste(&self, user: Option<JfId>) -> Option<&Taste> {
        user.and_then(|u| self.users.get(&u))
    }

    /// A user's affinity for an item (a show, for episodes' plays): positive
    /// for liked, negative for skipped or abandoned, 0 when unknown.
    #[must_use]
    pub fn user_affinity(&self, user: JfId, id: JfId) -> f32 {
        let t = self.taste(Some(user));
        self.index.get(&id).map_or(0.0, |&i| self.affinity(t, i))
    }

    pub(crate) fn affinity(&self, t: Option<&Taste>, i: Ix) -> f32 {
        t.and_then(|t| t.affinity.get(&i).copied()).unwrap_or(0.0)
    }

    /// Content similarity, blended with embeddings where both items have one.
    pub(crate) fn content_sim(&self, a: Ix, b: Ix) -> f32 {
        let c = dot(&self.content[a as usize], &self.content[b as usize]);
        if let Some(s) = self.sound.sim(a, b) {
            return 0.5 * c + 0.5 * s.max(0.0);
        }
        match (
            &self.nodes[a as usize].embedding,
            &self.nodes[b as usize].embedding,
        ) {
            (Some(x), Some(y)) => 0.6 * c + 0.4 * cosine(x, y).max(0.0),
            _ => c,
        }
    }

    fn kind_of(&self, i: Ix) -> ItemKind {
        self.nodes[i as usize].kind
    }

    /// Items like `id`, best first.
    ///
    /// Movies give movies, series give series (an episode or season stands
    /// for its series), albums give albums, artists give artists and tracks
    /// give tracks. Other kinds give nothing.
    #[must_use]
    pub fn similar(&self, id: JfId, scope: &Scope<'_>, limit: usize) -> Vec<JfId> {
        let Some(&seed) = self.index.get(&id) else {
            return Vec::new();
        };
        let n = &self.nodes[seed as usize];
        let seed = match n.kind {
            ItemKind::Episode | ItemKind::Season => match n.series {
                Some(s) => s,
                None => return Vec::new(),
            },
            _ => seed,
        };
        let taste = self.taste(scope.user);
        match self.kind_of(seed) {
            ItemKind::MusicArtist => {
                let Some(&a) = self.nodes[seed as usize].artists.first() else {
                    return Vec::new();
                };
                self.similar_artists(&[a], 0)
                    .into_iter()
                    .filter_map(|(b, _)| self.artists[b as usize].item)
                    .filter(|&i| self.visible(i, scope))
                    .filter(|&i| self.affinity(taste, i) > -0.3)
                    .take(limit)
                    .map(|i| self.nodes[i as usize].id)
                    .collect()
            }
            k @ (ItemKind::Movie
            | ItemKind::Trailer
            | ItemKind::Series
            | ItemKind::MusicAlbum
            | ItemKind::Audio) => {
                let target = if k == ItemKind::Trailer {
                    ItemKind::Movie
                } else {
                    k
                };
                let scored = self.score_like(seed, target, scope, |_| true);
                let picked = if target == ItemKind::Audio {
                    self.diverse_tracks(scored, limit, 2, 3)
                } else {
                    scored.into_iter().take(limit).map(|(i, _)| i).collect()
                };
                picked
                    .into_iter()
                    .map(|i| self.nodes[i as usize].id)
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// Candidates of `kind` scored by similarity to `seed`, best first.
    pub(crate) fn score_like(
        &self,
        seed: Ix,
        kind: ItemKind,
        scope: &Scope<'_>,
        keep: impl Fn(Ix) -> bool,
    ) -> Vec<(Ix, f32)> {
        let taste = self.taste(scope.user);
        let co: HashMap<Ix, f32> = self.collab[seed as usize].iter().copied().collect();
        let Some(cands) = self.of_kind.get(&kind) else {
            return Vec::new();
        };
        let scored: Vec<(Ix, f32)> = cands
            .iter()
            .copied()
            .filter(|&c| c != seed && self.visible(c, scope) && keep(c))
            .filter(|&c| self.affinity(taste, c) > -0.3)
            .filter_map(|c| {
                let s = self.content_sim(seed, c) + 0.6 * co.get(&c).copied().unwrap_or(0.0);
                (s > 0.0).then(|| (c, s + 0.02 * self.nodes[c as usize].rating / 10.0))
            })
            .collect();
        top_k(scored, 400)
    }

    /// Pick tracks in score order, at most `per_album` from one album and
    /// `per_artist` by one artist.
    pub(crate) fn diverse_tracks(
        &self,
        scored: Vec<(Ix, f32)>,
        limit: usize,
        per_album: usize,
        per_artist: usize,
    ) -> Vec<Ix> {
        let mut albums: HashMap<Ix, usize> = HashMap::new();
        let mut artists: HashMap<u32, usize> = HashMap::new();
        let mut out = Vec::new();
        for (i, _) in scored {
            let n = &self.nodes[i as usize];
            if n.album
                .is_some_and(|a| albums.get(&a).copied().unwrap_or(0) >= per_album)
                || n.artists
                    .first()
                    .is_some_and(|a| artists.get(a).copied().unwrap_or(0) >= per_artist)
            {
                continue;
            }
            if let Some(a) = n.album {
                *albums.entry(a).or_insert(0) += 1;
            }
            if let Some(&a) = n.artists.first() {
                *artists.entry(a).or_insert(0) += 1;
            }
            out.push(i);
            if out.len() >= limit {
                break;
            }
        }
        out
    }

    /// Artists close to all of `seeds`, best first, with the seeds left out.
    /// `skip_below` drops artists with fewer tracks than that.
    pub(crate) fn similar_artists(&self, seeds: &[u32], skip_below: usize) -> Vec<(u32, f32)> {
        let mut score: HashMap<u32, f32> = HashMap::new();
        for &s in seeds {
            let sv = &self.artist_content[s as usize];
            for (b, bv) in self.artist_content.iter().enumerate() {
                let b = b as u32;
                if b == s || bv.is_empty() {
                    continue;
                }
                let c = dot(sv, bv);
                if c > 0.05 {
                    let e = score.entry(b).or_insert(0.0);
                    *e = e.max(0.6 * c);
                }
            }
            for &(b, c) in &self.artist_collab[s as usize] {
                *score.entry(b).or_insert(0.0) += 0.8 * c;
            }
            // What listeners worldwide play together (ListenBrainz).
            for &(b, c) in &self.artist_world[s as usize] {
                *score.entry(b).or_insert(0.0) += WORLD_ARTIST_WEIGHT * c;
            }
        }
        let list: Vec<(u32, f32)> = score
            .into_iter()
            .filter(|(b, _)| !seeds.contains(b))
            .filter(|&(b, _)| {
                let a = &self.artists[b as usize];
                a.tracks.len() >= skip_below || (skip_below == 0 && a.item.is_some())
            })
            .map(|(b, s)| {
                (
                    b,
                    s + 0.05 * self.artist_popularity[b as usize]
                        + 0.05 * self.artist_world_popularity[b as usize],
                )
            })
            .collect();
        top_k(list, 200)
    }

    /// A user's taste profile over `kinds`: liked items' vectors summed by
    /// how much they're liked, disliked ones subtracted.
    pub(crate) fn profile(&self, t: &Taste, kinds: &[ItemKind]) -> SparseVec {
        let parts = t
            .affinity
            .iter()
            .filter(|&(&i, _)| kinds.contains(&self.kind_of(i)))
            .map(|(&i, &a)| {
                let w = if a > 0.0 { a } else { a * 0.5 };
                (&self.content[i as usize], w)
            });
        let mut v = weighted_sum(parts);
        v.retain(|e| e.1 > 0.0);
        normalize(&mut v);
        v
    }

    /// Things the user hasn't watched or heard that fit their taste, for
    /// `/Items/Suggestions`. `kinds` may hold `Movie`, `Series`,
    /// `MusicAlbum`, `MusicArtist` and `Audio`; empty means movies and series.
    #[must_use]
    pub fn suggestions(&self, kinds: &[ItemKind], scope: &Scope<'_>, limit: usize) -> Vec<JfId> {
        self.suggestions_counted(kinds, scope, limit).0
    }

    /// [`Self::suggestions`], plus how many items were eligible in all, for
    /// paging.
    #[must_use]
    pub fn suggestions_counted(
        &self,
        kinds: &[ItemKind],
        scope: &Scope<'_>,
        limit: usize,
    ) -> (Vec<JfId>, usize) {
        let kinds: Vec<ItemKind> = if kinds.is_empty() {
            vec![ItemKind::Movie, ItemKind::Series]
        } else {
            kinds.to_vec()
        };
        let taste = self.taste(scope.user);
        let mut pool: Vec<(Ix, f32)> = Vec::new();
        for &k in &kinds {
            if k == ItemKind::MusicArtist {
                pool.extend(self.suggest_artists(taste, scope));
                continue;
            }
            let Some(cands) = self.of_kind.get(&k) else {
                continue;
            };
            let profile = taste.map(|t| self.profile(t, &[k])).unwrap_or_default();
            let collab = taste.map(|t| self.collab_votes(t)).unwrap_or_default();
            for &c in cands {
                if !self.visible(c, scope) {
                    continue;
                }
                if let Some(t) = taste
                    && (t.affinity.contains_key(&c) || t.played.contains(&c))
                {
                    continue;
                }
                let n = &self.nodes[c as usize];
                let fresh = if (self.now - n.created_at).num_days() < 30 {
                    0.05
                } else {
                    0.0
                };
                let s = 0.6 * dot(&profile, &self.content[c as usize])
                    + 0.4 * collab.get(&c).copied().unwrap_or(0.0)
                    + 0.1 * self.popularity[c as usize]
                    + 0.05 * n.rating / 10.0
                    + fresh;
                pool.push((c, s));
            }
        }
        let eligible = pool.len();
        let pool = top_k(pool, limit.saturating_mul(4).max(40));
        let ids = self
            .mmr(pool, limit, 0.35)
            .into_iter()
            .map(|i| self.nodes[i as usize].id)
            .collect();
        (ids, eligible)
    }

    fn suggest_artists(&self, taste: Option<&Taste>, scope: &Scope<'_>) -> Vec<(Ix, f32)> {
        let liked: Vec<u32> = taste
            .map(|t| {
                top_k(
                    t.artist_affinity
                        .iter()
                        .filter(|e| *e.1 > 0.0)
                        .map(|(&a, &s)| (a, s))
                        .collect(),
                    20,
                )
            })
            .unwrap_or_default()
            .into_iter()
            .map(|(a, _)| a)
            .collect();
        let known: HashSet<u32> = taste
            .map(|t| t.artist_affinity.keys().copied().collect())
            .unwrap_or_default();
        let ranked: Vec<(u32, f32)> = if liked.is_empty() {
            self.artist_popularity
                .iter()
                .enumerate()
                .map(|(a, &p)| (a as u32, p))
                .collect()
        } else {
            self.similar_artists(&liked, 0)
        };
        ranked
            .into_iter()
            .filter(|(a, _)| !known.contains(a))
            .filter_map(|(a, s)| self.artists[a as usize].item.map(|i| (i, s)))
            .filter(|&(i, _)| self.visible(i, scope))
            .collect()
    }

    /// For each item, how strongly the user's liked items point at it
    /// through the collaborative tables.
    fn collab_votes(&self, t: &Taste) -> HashMap<Ix, f32> {
        let mut votes: HashMap<Ix, f32> = HashMap::new();
        let mut total = 0.0;
        for (&i, &a) in &t.affinity {
            if a <= 0.0 {
                continue;
            }
            total += a;
            for &(j, s) in &self.collab[i as usize] {
                *votes.entry(j).or_insert(0.0) += a * s;
            }
        }
        if total > 0.0 {
            for v in votes.values_mut() {
                *v /= total;
            }
        }
        votes
    }

    /// Maximal marginal relevance: take the best item, then keep taking the
    /// best one that isn't too like what's already been taken.
    pub(crate) fn mmr(&self, mut pool: Vec<(Ix, f32)>, limit: usize, lambda: f32) -> Vec<Ix> {
        let mut out: Vec<Ix> = Vec::new();
        while out.len() < limit && !pool.is_empty() {
            let (best, _) = pool
                .iter()
                .enumerate()
                .map(|(x, &(c, s))| {
                    let penalty = out
                        .iter()
                        .map(|&o| dot(&self.content[o as usize], &self.content[c as usize]))
                        .fold(0.0, f32::max);
                    (x, s - lambda * penalty)
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap_or((0, 0.0));
            out.push(pool.swap_remove(best).0);
        }
        out
    }

    /// Rows for the "Suggestions" tab of the movie library, like Jellyfin's
    /// `/Movies/Recommendations`, but ranked by taste rather than at random.
    #[must_use]
    pub fn movie_recommendations(
        &self,
        scope: &Scope<'_>,
        category_limit: usize,
        item_limit: usize,
    ) -> Vec<Category> {
        let Some(t) = self.taste(scope.user) else {
            return Vec::new();
        };
        let movie = |i: Ix| self.kind_of(i) == ItemKind::Movie;
        let unseen = |c: Ix| !t.played.contains(&c) && t.affinity.get(&c).is_none_or(|&a| a > -0.3);

        let mut recent: Vec<(Ix, chrono::DateTime<chrono::Utc>)> = t
            .last_played
            .iter()
            .filter(|&(&i, _)| movie(i) && self.visible(i, scope))
            .filter(|&(&i, _)| t.affinity.get(&i).is_none_or(|&a| a > 0.0))
            .map(|(&i, &at)| (i, at))
            .collect();
        recent.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let recent: Vec<Ix> = recent.into_iter().take(6).map(|(i, _)| i).collect();

        let mut liked: Vec<(Ix, f32)> = t
            .affinity
            .iter()
            // A baseline is shown by name, so it must be one the viewer may see.
            .filter(|&(&i, _)| movie(i) && self.visible(i, scope))
            .filter(|&(i, _)| {
                t.favorites.contains(i) || t.ratings.get(i).is_some_and(|&r| r >= 7.5)
            })
            .map(|(&i, &a)| (i, a))
            .collect();
        liked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let liked: Vec<Ix> = liked.into_iter().take(6).map(|(i, _)| i).collect();

        let profile = self.profile(t, &[ItemKind::Movie]);
        let by_taste = |pred: &dyn Fn(Ix) -> bool| -> Vec<JfId> {
            let Some(movies) = self.of_kind.get(&ItemKind::Movie) else {
                return Vec::new();
            };
            let scored: Vec<(Ix, f32)> = movies
                .iter()
                .copied()
                .filter(|&c| self.visible(c, scope) && unseen(c) && pred(c))
                .map(|c| {
                    (
                        c,
                        dot(&profile, &self.content[c as usize])
                            + 0.05 * self.nodes[c as usize].rating / 10.0,
                    )
                })
                .collect();
            top_k(scored, item_limit)
                .into_iter()
                .map(|(i, _)| self.nodes[i as usize].id)
                .collect()
        };
        let similar_rows = |seeds: &[Ix], kind: RecommendationKind| -> Vec<Category> {
            seeds
                .iter()
                .map(|&s| Category {
                    kind,
                    baseline_name: self.nodes[s as usize].name.clone(),
                    baseline_id: Some(self.nodes[s as usize].id),
                    items: self
                        .score_like(s, ItemKind::Movie, scope, unseen)
                        .into_iter()
                        .take(item_limit)
                        .map(|(i, _)| self.nodes[i as usize].id)
                        .collect(),
                })
                .collect()
        };
        let people = |seeds: &[Ix], directors: bool| -> Vec<String> {
            let mut count: HashMap<String, (usize, String)> = HashMap::new();
            for &s in seeds {
                let n = &self.nodes[s as usize];
                let list: &[String] = if directors {
                    &n.directors
                } else {
                    &n.actors[..n.actors.len().min(4)]
                };
                for p in list {
                    count.entry(key(p)).or_insert((0, p.clone())).0 += 1;
                }
            }
            let mut v: Vec<(usize, String)> = count.into_values().collect();
            v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            v.into_iter().take(4).map(|(_, n)| n).collect()
        };
        let person_rows =
            |names: Vec<String>, directors: bool, kind: RecommendationKind| -> Vec<Category> {
                names
                    .into_iter()
                    .map(|name| {
                        let k = key(&name);
                        let has = |c: Ix| {
                            let n = &self.nodes[c as usize];
                            let list = if directors { &n.directors } else { &n.actors };
                            list.iter().any(|p| key(p) == k)
                        };
                        Category {
                            kind,
                            items: by_taste(&has),
                            baseline_name: name,
                            baseline_id: None,
                        }
                    })
                    .collect()
            };

        use RecommendationKind as K;
        let groups: Vec<Vec<Category>> = vec![
            similar_rows(&recent, K::SimilarToRecentlyPlayed),
            similar_rows(&liked, K::SimilarToLikedItem),
            person_rows(
                people(&recent, true),
                true,
                K::HasDirectorFromRecentlyPlayed,
            ),
            person_rows(people(&recent, false), false, K::HasActorFromRecentlyPlayed),
            person_rows(people(&liked, true), true, K::HasLikedDirector),
            person_rows(people(&liked, false), false, K::HasLikedActor),
        ];
        // Take one row from each group in turn, skipping empty rows, repeats
        // of a baseline and rows mostly made of the movies of an earlier row
        // of the same sort (movie-based or person-based).
        let mut iters: Vec<_> = groups.into_iter().map(Vec::into_iter).collect();
        let mut out: Vec<Category> = Vec::new();
        let mut baselines: HashSet<String> = HashSet::new();
        loop {
            let mut any = false;
            for it in &mut iters {
                if out.len() >= category_limit {
                    return out;
                }
                for c in it.by_ref() {
                    any = true;
                    if c.items.is_empty() || !baselines.insert(key(&c.baseline_name)) {
                        continue;
                    }
                    let dup = out
                        .iter()
                        .filter(|o| o.kind.is_person() == c.kind.is_person())
                        .any(|o| {
                            let shared = c.items.iter().filter(|i| o.items.contains(i)).count();
                            shared * 4 > c.items.len() * 3
                        });
                    if !dup {
                        out.push(c);
                        break;
                    }
                }
            }
            if !any {
                return out;
            }
        }
    }
}
