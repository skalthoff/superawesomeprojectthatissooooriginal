//! Instant mixes: a playlist grown from a song, album, artist, genre or
//! playlist.
//!
//! Upstream Jellyfin picks random tracks sharing a genre with the seed. This
//! builds the mix around the seed's artists and the artists heard alongside
//! them, scores tracks by how well they fit the seed and the listener, and
//! then orders them so one artist or album never dominates a stretch.

use std::collections::{HashMap, HashSet};

use jf_core::id::JfId;
use jf_core::item::ItemKind;

use crate::model::{Model, key};
use crate::query::Scope;
use crate::signals::Ix;
use crate::sparse::{SparseVec, dot, normalize, top_k, weighted_sum};

/// What a mix starts from.
#[derive(Debug, Clone)]
pub enum MixSeed {
    /// A song, album, artist, playlist, music genre item or any folder of music.
    Item(JfId),
    /// A genre by name.
    Genre(String),
    /// An artist by name, for artists that have no item of their own.
    Artist(String),
}

/// A small, fast, seedable random source (SplitMix64).
pub(crate) struct Rng(pub u64);

impl Rng {
    pub(crate) fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// Tracks shorter than this are skits and interludes.
const MIN_TRACK_TICKS: i64 = 40 * 10_000_000;
/// Longer than this is a DJ mix or a live set.
const LONG_TRACK_TICKS: i64 = 15 * 60 * 10_000_000;
/// Tracks nearest in sound added to a mix's candidates.
pub(crate) const SOUND_CANDIDATES: usize = 300;
/// How much a track's worldwide listening adds (the songs people know).
pub(crate) const WORLD_TRACK_WEIGHT: f32 = 0.1;
/// How much sounding like the seeds adds to a candidate's score.
pub(crate) const SOUND_WEIGHT: f32 = 0.4;

pub(crate) struct Seeds {
    pub tracks: Vec<Ix>,
    pub artists: Vec<u32>,
    pub genre: Option<String>,
}

impl Model {
    fn audio_descendants(&self, root: Ix, out: &mut Vec<Ix>, depth: u8) {
        let Some(kids) = self.children.get(&root) else {
            return;
        };
        for &k in kids {
            if self.nodes[k as usize].kind == ItemKind::Audio {
                out.push(k);
            } else if depth > 0 {
                self.audio_descendants(k, out, depth - 1);
            }
        }
    }

    fn top_artists_of(&self, tracks: &[Ix], n: usize) -> Vec<u32> {
        let mut count: HashMap<u32, f32> = HashMap::new();
        for &t in tracks {
            for (x, &a) in self.nodes[t as usize].artists.iter().enumerate() {
                *count.entry(a).or_insert(0.0) += if x == 0 { 1.0 } else { 0.3 };
            }
        }
        top_k(count.into_iter().collect(), n)
            .into_iter()
            .map(|(a, _)| a)
            .collect()
    }

    fn resolve(&self, seed: &MixSeed) -> Option<Seeds> {
        let genre_seeds = |g: &str| -> Option<Seeds> {
            let g = key(g);
            let tracks = self.genre_tracks.get(&g)?;
            // The genre's leading artists: many tracks in it, and liked.
            let mut count: HashMap<u32, f32> = HashMap::new();
            for &t in tracks {
                if let Some(&a) = self.nodes[t as usize].artists.first() {
                    *count.entry(a).or_insert(0.0) += 1.0;
                }
            }
            let ranked: Vec<(u32, f32)> = count
                .into_iter()
                .map(|(a, c)| (a, c.ln_1p() + 2.0 * self.artist_popularity[a as usize]))
                .collect();
            Some(Seeds {
                tracks: Vec::new(),
                artists: top_k(ranked, 12).into_iter().map(|(a, _)| a).collect(),
                genre: Some(g),
            })
        };
        let artist_seeds = |a: u32| -> Seeds {
            let mut own: Vec<(Ix, f32)> = self.artists[a as usize]
                .tracks
                .iter()
                .map(|&t| (t, self.popularity[t as usize]))
                .collect();
            own.sort_by(|x, y| y.1.total_cmp(&x.1).then(x.0.cmp(&y.0)));
            Seeds {
                tracks: own.into_iter().take(8).map(|(t, _)| t).collect(),
                artists: vec![a],
                genre: None,
            }
        };
        match seed {
            MixSeed::Genre(g) => genre_seeds(g),
            MixSeed::Artist(name) => self
                .artist_by_name
                .get(&key(name))
                .map(|&a| artist_seeds(a)),
            MixSeed::Item(id) => {
                let &i = self.index.get(id)?;
                let n = &self.nodes[i as usize];
                match n.kind {
                    ItemKind::Audio => Some(Seeds {
                        tracks: vec![i],
                        artists: n.artists.iter().take(2).copied().collect(),
                        genre: None,
                    }),
                    ItemKind::MusicArtist => n.artists.first().map(|&a| artist_seeds(a)),
                    ItemKind::MusicGenre | ItemKind::Genre => genre_seeds(&n.name),
                    _ => {
                        let mut tracks = Vec::new();
                        self.audio_descendants(i, &mut tracks, 2);
                        if tracks.is_empty() {
                            return None;
                        }
                        let artists = self.top_artists_of(&tracks, 5);
                        tracks.truncate(60);
                        Some(Seeds {
                            tracks,
                            artists,
                            genre: None,
                        })
                    }
                }
            }
        }
    }

    /// An instant mix of up to `limit` tracks. `nonce` varies the mix
    /// between calls; the same nonce gives the same mix.
    #[must_use]
    pub fn instant_mix(
        &self,
        seed: &MixSeed,
        scope: &Scope<'_>,
        limit: usize,
        nonce: u64,
    ) -> Vec<JfId> {
        let Some(seeds) = self.resolve(seed) else {
            return Vec::new();
        };
        let mut first: Vec<Ix> = Vec::new();
        if let MixSeed::Item(id) = seed
            && let Some(&i) = self.index.get(id)
            && self.nodes[i as usize].kind == ItemKind::Audio
            && self.visible(i, scope)
        {
            first.push(i);
        }
        self.grow_mix(&seeds, &first, scope, limit, nonce, &HashSet::new())
            .into_iter()
            .map(|i| self.nodes[i as usize].id)
            .collect()
    }

    /// Grow a mix from resolved seeds: score candidates around the seed
    /// artists and tracks, then sequence them. `exclude` are tracks that
    /// must not appear (e.g. already used by another personal mix).
    pub(crate) fn grow_mix(
        &self,
        seeds: &Seeds,
        first: &[Ix],
        scope: &Scope<'_>,
        limit: usize,
        nonce: u64,
        exclude: &HashSet<Ix>,
    ) -> Vec<Ix> {
        if limit == 0 {
            return Vec::new();
        }
        let taste = self.taste(scope.user);
        let mut rng = Rng(nonce);

        // Where the mix should sound like: the seed tracks, or failing that
        // the seed artists.
        let mut centroid: SparseVec = if seeds.tracks.is_empty() {
            weighted_sum(
                seeds
                    .artists
                    .iter()
                    .map(|&a| (&self.artist_content[a as usize], 1.0)),
            )
        } else {
            weighted_sum(
                seeds
                    .tracks
                    .iter()
                    .map(|&t| (&self.content[t as usize], 1.0)),
            )
        };
        normalize(&mut centroid);

        // Artist neighbourhood.
        let mut artist_score: HashMap<u32, f32> = HashMap::new();
        for &a in &seeds.artists {
            artist_score.insert(a, 1.0);
        }
        for (b, s) in self.similar_artists(&seeds.artists, 3).into_iter().take(40) {
            artist_score.entry(b).or_insert(s.min(1.0));
        }
        // The listener's own favourite artists that fit get a look in too.
        if let Some(t) = taste {
            for (&a, &aff) in &t.artist_affinity {
                if aff > 0.5 && !artist_score.contains_key(&a) {
                    let fit = dot(&centroid, &self.artist_content[a as usize]);
                    if fit > 0.35 {
                        artist_score.insert(a, 0.5 * fit);
                    }
                }
            }
        }

        // Tracks heard next to the seed tracks.
        let mut co: HashMap<Ix, f32> = HashMap::new();
        for &t in &seeds.tracks {
            for &(j, s) in &self.collab[t as usize] {
                if self.nodes[j as usize].kind == ItemKind::Audio {
                    *co.entry(j).or_insert(0.0) += s;
                }
            }
        }

        let mut cands: HashSet<Ix> = co.keys().copied().collect();
        for &a in artist_score.keys() {
            cands.extend(self.artists[a as usize].tracks.iter().copied());
        }
        if let Some(g) = &seeds.genre
            && let Some(ts) = self.genre_tracks.get(g)
        {
            // Sample the genre so a huge one doesn't cost a full scan.
            let step = (ts.len() / 3000).max(1);
            let offset = (rng.next() * step as f32) as usize;
            cands.extend(ts.iter().skip(offset).step_by(step).copied());
        }
        let seed_set: HashSet<Ix> = seeds.tracks.iter().copied().collect();

        // How the mix should sound: the seed tracks, or a sample of the seed
        // artists' tracks. Tracks that sound close join the candidates even
        // when no metadata links them.
        let sound_q = if self.sound.is_empty() {
            None
        } else if seeds.tracks.is_empty() {
            self.sound.centroid(seeds.artists.iter().flat_map(|&a| {
                self.artists[a as usize]
                    .tracks
                    .iter()
                    .take(60)
                    .map(|&t| (t, 1.0))
            }))
        } else {
            self.sound.centroid(seeds.tracks.iter().map(|&t| (t, 1.0)))
        };
        if let Some(q) = &sound_q {
            let near = self.sound.nearest(q, SOUND_CANDIDATES, |i| {
                !exclude.contains(&i) && self.visible(i, scope)
            });
            cands.extend(near.into_iter().map(|(i, _)| i));
        }

        let recent_cutoff = self.now - chrono::Duration::hours(3);
        let mut scored: Vec<(Ix, f32)> = Vec::new();
        // A fixed order, so the same nonce gives the same mix.
        let mut cands: Vec<Ix> = cands.into_iter().collect();
        cands.sort_unstable();
        for c in cands {
            let n = &self.nodes[c as usize];
            if exclude.contains(&c) || !self.visible(c, scope) {
                continue;
            }
            if n.runtime.is_some_and(|r| r < MIN_TRACK_TICKS) && !seed_set.contains(&c) {
                continue;
            }
            let aff = self.affinity(taste, c);
            if aff < -0.3 {
                continue;
            }
            let artist = n
                .artists
                .iter()
                .filter_map(|a| artist_score.get(a))
                .copied()
                .fold(0.0, f32::max);
            let mut s = 0.45 * artist
                + 0.35 * dot(&centroid, &self.content[c as usize])
                + 0.5 * co.get(&c).copied().unwrap_or(0.0).min(1.0)
                + 0.12 * self.popularity[c as usize]
                + WORLD_TRACK_WEIGHT * self.world_popularity[c as usize]
                + 0.2 * aff.max(0.0).tanh()
                + 0.25 * rng.next();
            if let Some(q) = &sound_q
                && let Some(sim) = self.sound.sim_to(q, c)
            {
                s += SOUND_WEIGHT * sim.max(0.0);
            }
            if let Some(g) = &seeds.genre
                && !n.genres.contains(g)
            {
                s *= 0.6;
            }
            if n.runtime.is_some_and(|r| r > LONG_TRACK_TICKS) {
                s *= 0.6;
            }
            if let Some(t) = taste
                && t.last_played.get(&c).is_some_and(|&at| at > recent_cutoff)
            {
                s *= 0.4;
            }
            scored.push((c, s));
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));

        self.sequence(first, scored, &seeds.artists, limit)
    }

    /// Order scored tracks into a playlist: an artist doesn't come back
    /// within three tracks, and no artist or album takes over the mix. The
    /// rules relax if there aren't enough tracks to follow them.
    pub(crate) fn sequence(
        &self,
        first: &[Ix],
        mut rest: Vec<(Ix, f32)>,
        seed_artists: &[u32],
        limit: usize,
    ) -> Vec<Ix> {
        let seed_cap = (limit / 4).max(3);
        let other_cap = (limit / 10).max(2);
        let album_cap = (limit / 12).max(2);
        rest.truncate(limit.saturating_mul(8).max(1500));
        let mut st = Sequence::default();
        for &i in first {
            st.take(self, i);
        }
        // Caps loosen pass by pass when there aren't enough tracks to keep
        // to them; spacing goes only in the last pass.
        for pass in 0..4 {
            let loosen = 1usize << pass;
            let mut x = 0;
            while x < rest.len() && st.out.len() < limit {
                let i = rest[x].0;
                let n = &self.nodes[i as usize];
                let artist = n.artists.first().copied();
                if st.used.contains(&i)
                    || artist.is_some_and(|a| st.songs.contains(&(a, key(&n.name))))
                {
                    rest.remove(x);
                    continue;
                }
                let spaced = pass == 3
                    || artist.is_none_or(|a| {
                        !st.out
                            .iter()
                            .rev()
                            .take(3)
                            .any(|&o| self.nodes[o as usize].artists.first() == Some(&a))
                    });
                let capped = pass < 3
                    && (artist.is_some_and(|a| {
                        let cap = if seed_artists.contains(&a) {
                            seed_cap
                        } else {
                            other_cap
                        };
                        st.per_artist.get(&a).copied().unwrap_or(0) >= cap * loosen
                    }) || n.album.is_some_and(|al| {
                        st.per_album.get(&al).copied().unwrap_or(0) >= album_cap * loosen
                    }));
                if spaced && !capped {
                    st.take(self, i);
                    rest.remove(x);
                    // Look again from the top: the best track may fit now.
                    x = 0;
                } else {
                    x += 1;
                }
            }
            if st.out.len() >= limit {
                break;
            }
        }
        st.out
    }
}

#[derive(Default)]
struct Sequence {
    out: Vec<Ix>,
    used: HashSet<Ix>,
    /// Artist and song name, so the same song from two albums plays once.
    songs: HashSet<(u32, String)>,
    per_artist: HashMap<u32, usize>,
    per_album: HashMap<Ix, usize>,
}

impl Sequence {
    fn take(&mut self, m: &Model, i: Ix) {
        let n = &m.nodes[i as usize];
        self.used.insert(i);
        if let Some(&a) = n.artists.first() {
            *self.per_artist.entry(a).or_insert(0) += 1;
            self.songs.insert((a, key(&n.name)));
        }
        if let Some(al) = n.album {
            *self.per_album.entry(al).or_insert(0) += 1;
        }
        self.out.push(i);
    }
}
