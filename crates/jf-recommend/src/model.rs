//! Building the in-memory model from a snapshot.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;

use crate::input::{ItemInput, Snapshot, StreamingSignal, WorldInput};
use crate::signals::{self, Ix, Play};
use crate::sound::Sound;
use crate::sparse::{Bag, SparseVec, Vocab, top_k};

/// Tuning knobs. The defaults suit a household server.
#[derive(Debug, Clone)]
pub struct Params {
    /// How fast old video plays stop counting.
    pub video_half_life_days: f64,
    /// How fast old listens stop counting; music taste drifts faster.
    pub music_half_life_days: f64,
    /// A pause longer than this starts a new listening session.
    pub session_gap_minutes: i64,
    /// Tracks this far apart in a session still count as heard together.
    pub session_window: usize,
    /// Neighbours kept per item in the collaborative tables.
    pub neighbours: usize,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            video_half_life_days: 540.0,
            music_half_life_days: 150.0,
            session_gap_minutes: 30,
            session_window: 5,
            neighbours: 60,
        }
    }
}

/// An item as the model keeps it.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub id: JfId,
    pub kind: ItemKind,
    pub name: String,
    pub library: Option<JfId>,
    pub parent: Option<Ix>,
    pub series: Option<Ix>,
    pub album: Option<Ix>,
    pub artists: Vec<u32>,
    pub year: Option<i32>,
    pub rating: f32,
    pub runtime: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub genres: Vec<String>,
    pub directors: Vec<String>,
    pub actors: Vec<String>,
    pub embedding: Option<Vec<f32>>,
}

/// A music artist, whether or not the library has an item for them.
#[derive(Debug, Clone, Default)]
pub(crate) struct Artist {
    pub name: String,
    pub item: Option<Ix>,
    pub tracks: Vec<Ix>,
}

/// What one user likes, derived from their plays, favourites and ratings.
#[derive(Debug, Clone, Default)]
pub(crate) struct Taste {
    /// Positive for liked, negative for skipped or abandoned.
    pub affinity: HashMap<Ix, f32>,
    pub artist_affinity: HashMap<u32, f32>,
    pub last_played: HashMap<Ix, DateTime<Utc>>,
    /// Watched or listened through (or marked played).
    pub played: HashSet<Ix>,
    pub favorites: HashSet<Ix>,
    pub ratings: HashMap<Ix, f32>,
}

/// The built model. Immutable; rebuild it to take in new plays.
pub struct Model {
    pub(crate) now: DateTime<Utc>,
    pub(crate) nodes: Vec<Node>,
    pub(crate) index: HashMap<JfId, Ix>,
    pub(crate) of_kind: HashMap<ItemKind, Vec<Ix>>,
    pub(crate) children: HashMap<Ix, Vec<Ix>>,
    pub(crate) content: Vec<SparseVec>,
    pub(crate) collab: Vec<Vec<(Ix, f32)>>,
    pub(crate) artists: Vec<Artist>,
    /// Every spelling of an artist's name seen, keyed by [`key`].
    pub(crate) artist_by_name: HashMap<String, u32>,
    pub(crate) artist_content: Vec<SparseVec>,
    pub(crate) artist_collab: Vec<Vec<(u32, f32)>>,
    pub(crate) genre_tracks: HashMap<String, Vec<Ix>>,
    /// 0 to 1 within each kind: how many people like it.
    pub(crate) popularity: Vec<f32>,
    pub(crate) artist_popularity: Vec<f32>,
    pub(crate) users: HashMap<JfId, Taste>,
    /// How analysed tracks sound.
    pub(crate) sound: Sound,
    /// Similar artists by worldwide listening (ListenBrainz), 0 to 1.
    pub(crate) artist_world: Vec<Vec<(u32, f32)>>,
    /// 0 to 1 per item: how many people worldwide listen to it (tracks
    /// with a known recording; others 0).
    pub(crate) world_popularity: Vec<f32>,
    /// 0 to 1 per artist, the same for artists.
    pub(crate) artist_world_popularity: Vec<f32>,
}

pub(crate) fn key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn decade(year: Option<i32>) -> Option<String> {
    year.filter(|&y| y > 1800)
        .map(|y| format!("dec:{}", y / 10 * 10))
}

fn is_video_title(k: ItemKind) -> bool {
    matches!(k, ItemKind::Movie | ItemKind::Series | ItemKind::Trailer)
}

impl Model {
    /// An empty model, for before the first build.
    #[must_use]
    pub fn empty() -> Self {
        Self::build(Snapshot::default(), Params::default(), Utc::now())
    }

    /// Number of items the model knows.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Music genre names known to the model, lowercased.
    pub fn music_genres(&self) -> impl Iterator<Item = &str> {
        self.genre_tracks.keys().map(String::as_str)
    }

    /// Every spelling of every artist name known to the model, lowercased.
    pub fn artist_names(&self) -> impl Iterator<Item = &str> {
        self.artist_by_name.keys().map(String::as_str)
    }

    /// Whether the model knows the item.
    #[must_use]
    pub fn contains(&self, id: JfId) -> bool {
        self.index.contains_key(&id)
    }

    /// When the model was built.
    #[must_use]
    pub fn built_at(&self) -> DateTime<Utc> {
        self.now
    }

    /// Build the model. CPU-bound: run it off the async runtime.
    #[must_use]
    pub fn build(snapshot: Snapshot, params: Params, now: DateTime<Utc>) -> Self {
        let Snapshot {
            items,
            user_data,
            events,
            playlists,
            world,
            streaming,
        } = snapshot;

        let index: HashMap<JfId, Ix> = items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.id, i as Ix))
            .collect();
        let ix = |id: Option<JfId>| id.and_then(|id| index.get(&id).copied());

        // Artists come from track and album tags as well as artist items.
        // They line up by MusicBrainz id where one is known for the name
        // (so "Beyoncé" and "Beyonce" are one artist), else by name.
        let mbids = artist_mbids(&items);
        let mut artists: Vec<Artist> = Vec::new();
        let mut artist_index: HashMap<String, u32> = HashMap::new();
        let mut artist_by_name: HashMap<String, u32> = HashMap::new();
        let mut artist_id = |name: &str| -> Option<u32> {
            let name_key = key(name);
            if name_key.is_empty() {
                return None;
            }
            let k = mbids
                .get(&name_key)
                .map_or_else(|| name_key.clone(), |m| format!("mb:{m}"));
            let a = *artist_index.entry(k).or_insert_with(|| {
                artists.push(Artist {
                    name: name.trim().to_owned(),
                    ..Artist::default()
                });
                (artists.len() - 1) as u32
            });
            artist_by_name.entry(name_key).or_insert(a);
            Some(a)
        };

        let mut nodes: Vec<Node> = Vec::with_capacity(items.len());
        for it in &items {
            let parent = ix(it.parent_id);
            let album = ix(it.album_id)
                .or(parent)
                .filter(|&p| items[p as usize].kind == ItemKind::MusicAlbum);
            let mut names: Vec<&str> = Vec::new();
            match it.kind {
                ItemKind::Audio => {
                    names.extend(it.artists.iter().map(String::as_str));
                    names.extend(it.album_artists.iter().map(String::as_str));
                    if let Some(a) = album {
                        names.extend(items[a as usize].album_artists.iter().map(String::as_str));
                    }
                }
                ItemKind::MusicAlbum => {
                    names.extend(it.album_artists.iter().map(String::as_str));
                    names.extend(it.artists.iter().map(String::as_str));
                }
                ItemKind::MusicArtist => names.push(&it.name),
                _ => {}
            }
            let mut art: Vec<u32> = Vec::new();
            for n in names {
                if let Some(a) = artist_id(n)
                    && !art.contains(&a)
                {
                    art.push(a);
                }
            }
            let person = |kind: &str, max: usize| -> Vec<String> {
                it.people
                    .iter()
                    .filter(|(k, _)| k.eq_ignore_ascii_case(kind))
                    .take(max)
                    .map(|(_, n)| n.clone())
                    .collect()
            };
            nodes.push(Node {
                id: it.id,
                kind: it.kind,
                name: it.name.clone(),
                library: it.library_id,
                parent,
                series: ix(it.series_id),
                album,
                artists: art,
                year: it.production_year,
                rating: it.community_rating.unwrap_or(0.0) as f32,
                runtime: it.run_time_ticks.filter(|&r| r > 0),
                created_at: it.created_at,
                genres: it.genres.iter().map(|g| key(g)).collect(),
                directors: person("Director", 4),
                actors: person("Actor", 8),
                embedding: it.embedding.clone(),
            });
        }

        let mut of_kind: HashMap<ItemKind, Vec<Ix>> = HashMap::new();
        let mut children: HashMap<Ix, Vec<Ix>> = HashMap::new();
        for (i, n) in nodes.iter().enumerate() {
            of_kind.entry(n.kind).or_default().push(i as Ix);
            if let Some(p) = n.parent {
                children.entry(p).or_default().push(i as Ix);
            }
            if let Some(a) = n.album
                && Some(a) != n.parent
            {
                children.entry(a).or_default().push(i as Ix);
            }
            if n.kind == ItemKind::Episode
                && let Some(s) = n.series
                && Some(s) != n.parent
            {
                children.entry(s).or_default().push(i as Ix);
            }
        }
        // A playlist's children are its entries, not what sits under it.
        for (p, entries) in &playlists {
            if let Some(&pi) = index.get(p) {
                children.insert(
                    pi,
                    entries
                        .iter()
                        .filter_map(|e| index.get(e).copied())
                        .collect(),
                );
            }
        }
        // Artist items and tracks.
        for (i, n) in nodes.iter().enumerate() {
            match n.kind {
                ItemKind::MusicArtist => {
                    if let Some(&a) = n.artists.first() {
                        artists[a as usize].item.get_or_insert(i as Ix);
                    }
                }
                ItemKind::Audio => {
                    for &a in &n.artists {
                        artists[a as usize].tracks.push(i as Ix);
                    }
                }
                _ => {}
            }
        }
        // Tracks without genres take their album's.
        for i in 0..nodes.len() {
            if nodes[i].kind == ItemKind::Audio
                && nodes[i].genres.is_empty()
                && let Some(a) = nodes[i].album
            {
                nodes[i].genres = nodes[a as usize].genres.clone();
            }
            if nodes[i].year.is_none()
                && let Some(a) = nodes[i].album
            {
                nodes[i].year = nodes[a as usize].year;
            }
        }

        let mut genre_tracks: HashMap<String, Vec<Ix>> = HashMap::new();
        for (i, n) in nodes.iter().enumerate() {
            if n.kind == ItemKind::Audio {
                for g in &n.genres {
                    genre_tracks.entry(g.clone()).or_default().push(i as Ix);
                }
            }
        }

        // Tracks' audio embeddings move into their own compact table.
        let sound = Sound::build(&mut nodes);
        let (content, artist_content) = content_vectors(&items, &nodes, &children, &artists);

        // Taste.
        let mut plays = signals::plays(&events, &index, |i| nodes[i as usize].runtime);
        signals::mark_listening_breaks(&mut plays, |i| nodes[i as usize].kind == ItemKind::Audio);
        let users = tastes(
            &nodes,
            &plays,
            &user_data,
            &Elsewhere {
                signals: &streaming,
                artists: &artists,
                artist_by_name: &artist_by_name,
            },
            &index,
            &params,
            now,
        );

        let collab = collaborative(&nodes, &users, &plays, &params);
        let artist_collab = artist_collaborative(&nodes, artists.len(), &plays, &params);
        let (popularity, artist_popularity) = popularity(&nodes, artists.len(), &users);
        let by_mbid: HashMap<String, u32> = artist_index
            .iter()
            .filter_map(|(k, &a)| Some((k.strip_prefix("mb:")?.to_owned(), a)))
            .collect();
        let (artist_world, world_popularity, artist_world_popularity) =
            world_signals(&world, &items, &nodes, &by_mbid, artists.len());

        Self {
            now,
            nodes,
            index,
            of_kind,
            children,
            content,
            collab,
            artists,
            artist_by_name,
            artist_content,
            artist_collab,
            genre_tracks,
            popularity,
            artist_popularity,
            users,
            sound,
            artist_world,
            world_popularity,
            artist_world_popularity,
        }
    }
}

/// Listeners on a log scale, 0 to 1 against the most listened.
fn listener_scale(rows: impl Iterator<Item = i64> + Clone) -> impl Fn(i64) -> f32 {
    let top = rows.max().unwrap_or(0).max(1) as f32;
    move |n: i64| ((n.max(0) as f32).ln_1p() / top.ln_1p()).clamp(0.0, 1.0)
}

/// ListenBrainz data lined up with the library's artists and tracks.
#[allow(clippy::type_complexity)]
fn world_signals(
    world: &WorldInput,
    items: &[ItemInput],
    nodes: &[Node],
    by_mbid: &HashMap<String, u32>,
    n_artists: usize,
) -> (Vec<Vec<(u32, f32)>>, Vec<f32>, Vec<f32>) {
    let mut similar: Vec<HashMap<u32, f32>> = vec![HashMap::new(); n_artists];
    for (a, b, s) in &world.similar_artists {
        if let (Some(&a), Some(&b)) = (by_mbid.get(a), by_mbid.get(b))
            && a != b
        {
            let e = similar[a as usize].entry(b).or_insert(0.0);
            *e = e.max(*s);
            // Liking goes both ways, a little less strongly.
            let e = similar[b as usize].entry(a).or_insert(0.0);
            *e = e.max(0.7 * s);
        }
    }
    let artist_world = similar
        .into_iter()
        .map(|m| {
            let mut v: Vec<(u32, f32)> = m.into_iter().collect();
            v.sort_unstable_by(|x, y| y.1.total_cmp(&x.1).then(x.0.cmp(&y.0)));
            v
        })
        .collect();

    let scale = listener_scale(world.artist_listeners.iter().map(|r| r.1));
    let mut artist_pop = vec![0f32; n_artists];
    for (m, n) in &world.artist_listeners {
        if let Some(&a) = by_mbid.get(m) {
            artist_pop[a as usize] = scale(*n);
        }
    }
    let recordings: HashMap<&str, i64> = world
        .recording_listeners
        .iter()
        .map(|(m, n)| (m.as_str(), *n))
        .collect();
    let scale = listener_scale(world.recording_listeners.iter().map(|r| r.1));
    let mut pop = vec![0f32; nodes.len()];
    if !recordings.is_empty() {
        for (i, (it, n)) in items.iter().zip(nodes).enumerate() {
            if n.kind != ItemKind::Audio {
                continue;
            }
            let rec = it
                .provider_ids
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("MusicBrainzRecording"))
                .and_then(|(_, v)| recordings.get(v.trim().to_lowercase().as_str()));
            if let Some(&l) = rec {
                pop[i] = scale(l);
            }
        }
    }
    (artist_world, pop, artist_pop)
}

/// Artist name to MusicBrainz artist id, from artist items, tracks and
/// albums. Jellyfin joins several ids with `/` for several artists.
fn artist_mbids(items: &[ItemInput]) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    let provider = |it: &ItemInput, p: &str| -> Option<Vec<String>> {
        it.provider_ids
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(p))
            .map(|(_, v)| {
                v.split('/')
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
    };
    let mut add = |names: &[String], ids: Option<Vec<String>>| {
        if let Some(ids) = ids
            && ids.len() == names.len()
        {
            for (n, m) in names.iter().zip(ids) {
                out.entry(key(n)).or_insert(m);
            }
        }
    };
    // Artist items first: their id is the most trustworthy.
    for it in items.iter().filter(|i| i.kind == ItemKind::MusicArtist) {
        add(
            std::slice::from_ref(&it.name),
            provider(it, "MusicBrainzArtist"),
        );
    }
    for it in items {
        match it.kind {
            ItemKind::Audio => {
                add(&it.artists, provider(it, "MusicBrainzArtist"));
                add(&it.album_artists, provider(it, "MusicBrainzAlbumArtist"));
            }
            ItemKind::MusicAlbum => {
                add(&it.album_artists, provider(it, "MusicBrainzAlbumArtist"));
            }
            _ => {}
        }
    }
    out
}

/// TF-IDF vectors over metadata, one group per kind of thing compared.
fn content_vectors(
    items: &[ItemInput],
    nodes: &[Node],
    children: &HashMap<Ix, Vec<Ix>>,
    artists: &[Artist],
) -> (Vec<SparseVec>, Vec<SparseVec>) {
    let mut vocab = Vocab::default();
    let mut video: Vec<Bag> = Vec::new();
    let mut video_ix: Vec<usize> = Vec::new();
    let mut albums: Vec<Bag> = Vec::new();
    let mut album_ix: Vec<usize> = Vec::new();
    let mut tracks: Vec<Bag> = Vec::new();
    let mut track_ix: Vec<usize> = Vec::new();

    for (i, (it, n)) in items.iter().zip(nodes).enumerate() {
        let mut b = Bag::default();
        let mut tok = |b: &mut Bag, t: String, w: f32| {
            let id = vocab.id(&t);
            b.set_max(id, w);
        };
        if is_video_title(n.kind) {
            for g in &n.genres {
                tok(&mut b, format!("g:{g}"), 1.0);
            }
            for s in &it.studios {
                tok(&mut b, format!("s:{}", key(s)), 0.5);
            }
            for t in &it.tags {
                tok(&mut b, format!("t:{}", key(t)), 0.6);
            }
            for d in &n.directors {
                tok(&mut b, format!("p:{}", key(d)), 1.2);
            }
            for (k, w) in &it.people {
                if k.eq_ignore_ascii_case("Writer") {
                    tok(&mut b, format!("p:{}", key(w)), 0.6);
                }
            }
            for (rank, a) in n.actors.iter().enumerate() {
                // Leads count more than the rest of the cast.
                tok(&mut b, format!("p:{}", key(a)), 0.9 - rank as f32 * 0.07);
            }
            if let Some(c) = &it.collection {
                tok(&mut b, format!("c:{}", key(c)), 2.0);
            }
            if let Some(d) = decade(n.year) {
                tok(&mut b, d, 0.3);
            }
            video.push(b);
            video_ix.push(i);
        } else if n.kind == ItemKind::MusicAlbum || n.kind == ItemKind::Audio {
            let mut genres: Vec<&String> = n.genres.iter().collect();
            let kids = children.get(&(i as Ix));
            if n.kind == ItemKind::MusicAlbum
                && let Some(k) = kids
            {
                for &t in k {
                    genres.extend(nodes[t as usize].genres.iter());
                }
            }
            for g in genres {
                tok(&mut b, format!("g:{g}"), 1.0);
            }
            for (j, &a) in n.artists.iter().enumerate() {
                let w = if j == 0 { 1.5 } else { 0.9 };
                tok(&mut b, format!("ar:{}", key(&artists[a as usize].name)), w);
            }
            for t in &it.tags {
                tok(&mut b, format!("t:{}", key(t)), 0.5);
            }
            for s in &it.studios {
                tok(&mut b, format!("s:{}", key(s)), 0.3);
            }
            if let Some(d) = decade(n.year) {
                tok(&mut b, d, 0.35);
            }
            if n.kind == ItemKind::MusicAlbum {
                albums.push(b);
                album_ix.push(i);
            } else {
                tracks.push(b);
                track_ix.push(i);
            }
        }
    }

    let mut content = vec![SparseVec::new(); nodes.len()];
    for (bags, ixs) in [(video, video_ix), (albums, album_ix), (tracks, track_ix)] {
        for (v, i) in crate::sparse::tfidf(&bags).into_iter().zip(ixs) {
            content[i] = v;
        }
    }

    // Artists: their own genres plus what their tracks are tagged with.
    let mut artist_bags = vec![Bag::default(); artists.len()];
    for (a, artist) in artists.iter().enumerate() {
        let b = &mut artist_bags[a];
        let mut counts: HashMap<String, f32> = HashMap::new();
        for &t in &artist.tracks {
            let n = &nodes[t as usize];
            for g in &n.genres {
                *counts.entry(format!("g:{g}")).or_insert(0.0) += 1.0;
            }
            if let Some(d) = decade(n.year) {
                *counts.entry(d).or_insert(0.0) += 0.3;
            }
        }
        if let Some(i) = artist.item {
            let it = &items[i as usize];
            for g in &it.genres {
                *counts.entry(format!("g:{}", key(g))).or_insert(0.0) += 3.0;
            }
            for t in &it.tags {
                *counts.entry(format!("t:{}", key(t))).or_insert(0.0) += 1.0;
            }
        }
        for (t, c) in counts {
            let id = vocab.id(&t);
            b.add(id, c.ln_1p());
        }
    }
    let artist_content = crate::sparse::tfidf(&artist_bags);
    (content, artist_content)
}

/// Taste from outside this server: linked streaming accounts, and the
/// artists they can be matched to by name.
struct Elsewhere<'a> {
    signals: &'a [StreamingSignal],
    artists: &'a [Artist],
    artist_by_name: &'a HashMap<String, u32>,
}

/// A strong streaming signal (a top track, a saved song) counts about as
/// much as a favourite here (1.5).
const STREAMING_WEIGHT: f32 = 1.5;
/// An artist known only by name, with no item to hang the signal on, goes
/// straight into artist affinity at this share.
const NAME_ONLY_ARTIST: f32 = 0.5;

fn tastes(
    nodes: &[Node],
    plays: &[Play],
    user_data: &[crate::input::UserDataInput],
    elsewhere: &Elsewhere<'_>,
    index: &HashMap<JfId, Ix>,
    params: &Params,
    now: DateTime<Utc>,
) -> HashMap<JfId, Taste> {
    let mut users: HashMap<JfId, Taste> = HashMap::new();
    let mut raw: HashMap<(JfId, Ix), f32> = HashMap::new();
    for p in plays {
        let n = &nodes[p.item as usize];
        let audio = n.kind == ItemKind::Audio;
        let hl = if audio {
            params.music_half_life_days
        } else {
            params.video_half_life_days
        };
        let w = signals::outcome(p, audio) * signals::decay(now, p.at, hl);
        *raw.entry((p.user, p.item)).or_insert(0.0) += w;
        let t = users.entry(p.user).or_default();
        let lp = t.last_played.entry(p.item).or_insert(p.at);
        if p.at > *lp {
            *lp = p.at;
        }
        if p.finished || p.completion.is_some_and(|c| c >= 0.8) {
            t.played.insert(p.item);
        }
    }
    for ud in user_data {
        let Some(&i) = index.get(&ud.item_id) else {
            continue;
        };
        let t = users.entry(ud.user_id).or_default();
        let audio = nodes[i as usize].kind == ItemKind::Audio;
        let hl = if audio {
            params.music_half_life_days
        } else {
            params.video_half_life_days
        };
        let r = raw.entry((ud.user_id, i)).or_insert(0.0);
        let had_plays = t.last_played.contains_key(&i);
        if !had_plays && (ud.played || ud.play_count > 0) {
            // Plays from before the event log: count only, no outcome.
            let when = ud
                .last_played_at
                .unwrap_or(now - chrono::Duration::days(365));
            *r += 0.8 * (ud.play_count.max(1) as f32).ln_1p() * signals::decay(now, when, hl);
        }
        if ud.played {
            t.played.insert(i);
        }
        if let Some(lp) = ud.last_played_at {
            let e = t.last_played.entry(i).or_insert(lp);
            if lp > *e {
                *e = lp;
            }
        }
        if ud.is_favorite {
            *r += 1.5;
            t.favorites.insert(i);
        }
        if let Some(rating) = ud.rating {
            *r += ((rating - 5.0) / 5.0 * 1.5) as f32;
            t.ratings.insert(i, rating as f32);
        }
    }
    // Linked Spotify/Tidal accounts: what the user loves elsewhere counts
    // from day one, before they've played anything here.
    let mut name_only: HashMap<(JfId, u32), f32> = HashMap::new();
    for sig in elsewhere.signals {
        let Some((strength, about_artist)) = sig.strength() else {
            continue;
        };
        let mut w = strength * sig.confidence.clamp(0.0, 1.0) * STREAMING_WEIGHT;
        if sig.kind == "recent"
            && let Some(at) = sig.at
        {
            w *= signals::decay(now, at, params.music_half_life_days);
        }
        let matched = sig
            .item
            .and_then(|id| index.get(&id).copied())
            .filter(|&i| {
                let k = nodes[i as usize].kind;
                k == ItemKind::Audio || k == ItemKind::MusicArtist
            });
        users.entry(sig.user).or_default();
        if let Some(i) = matched {
            *raw.entry((sig.user, i)).or_insert(0.0) += w;
            continue;
        }
        // Unmatched: lean on the artist, a little for a track, fully for
        // an artist signal.
        // A collaboration arrives as "A, B": try the whole name, then each.
        let found: Vec<u32> = match elsewhere.artist_by_name.get(&key(&sig.artist)) {
            Some(&a) => vec![a],
            None => sig
                .artist
                .split([',', '&'])
                .filter_map(|n| elsewhere.artist_by_name.get(&key(n)).copied())
                .collect(),
        };
        let w = if about_artist { w } else { 0.3 * w };
        for a in found {
            match elsewhere.artists[a as usize].item {
                Some(item) => *raw.entry((sig.user, item)).or_insert(0.0) += w,
                None => *name_only.entry((sig.user, a)).or_insert(0.0) += NAME_ONLY_ARTIST * w,
            }
        }
    }

    for ((u, i), r) in raw {
        if r != 0.0 {
            users
                .entry(u)
                .or_default()
                .affinity
                .insert(i, signals::squash(r));
        }
    }

    // Roll episodes up to series, tracks up to albums and artists.
    for t in users.values_mut() {
        let mut series: HashMap<Ix, (f32, u32)> = HashMap::new();
        let mut albums: HashMap<Ix, (f32, u32)> = HashMap::new();
        let mut artists: HashMap<u32, (f32, u32)> = HashMap::new();
        for (&i, &a) in &t.affinity {
            let n = &nodes[i as usize];
            match n.kind {
                ItemKind::Episode => {
                    if let Some(s) = n.series {
                        let e = series.entry(s).or_insert((0.0, 0));
                        e.0 += a;
                        e.1 += 1;
                    }
                }
                ItemKind::Audio => {
                    if let Some(al) = n.album {
                        let e = albums.entry(al).or_insert((0.0, 0));
                        e.0 += a;
                        e.1 += 1;
                    }
                    for &ar in &n.artists {
                        let e = artists.entry(ar).or_insert((0.0, 0));
                        e.0 += a;
                        e.1 += 1;
                    }
                }
                ItemKind::MusicAlbum => {
                    for &ar in &n.artists {
                        let e = artists.entry(ar).or_insert((0.0, 0));
                        e.0 += a;
                        e.1 += 1;
                    }
                }
                ItemKind::MusicArtist => {
                    if let Some(&ar) = n.artists.first() {
                        let e = artists.entry(ar).or_insert((0.0, 0));
                        e.0 += a * 2.0;
                        e.1 += 1;
                    }
                }
                _ => {}
            }
        }
        let roll = |(sum, n): (f32, u32)| sum / (n as f32).sqrt();
        for (s, v) in series {
            *t.affinity.entry(s).or_insert(0.0) += roll(v);
            // A series counts as played once any episode is.
            t.played.insert(s);
        }
        for (al, v) in albums {
            *t.affinity.entry(al).or_insert(0.0) += roll(v);
        }
        t.artist_affinity = artists.into_iter().map(|(a, v)| (a, roll(v))).collect();
    }
    for ((u, a), w) in name_only {
        if let Some(t) = users.get_mut(&u) {
            *t.artist_affinity.entry(a).or_insert(0.0) += w;
        }
    }
    users
}

/// Item-to-item similarity from what people did.
///
/// Video: two titles are close when the same people liked both (cosine over
/// users, shrunk while few people overlap). Music: two tracks or albums are
/// close when they are played near each other in a listening session.
fn collaborative(
    nodes: &[Node],
    users: &HashMap<JfId, Taste>,
    plays: &[Play],
    params: &Params,
) -> Vec<Vec<(Ix, f32)>> {
    let mut pairs: HashMap<(Ix, Ix), f32> = HashMap::new();
    let mut norm: HashMap<Ix, f32> = HashMap::new();
    let mut overlap: HashMap<(Ix, Ix), u32> = HashMap::new();

    for t in users.values() {
        let liked: Vec<(Ix, f32)> = t
            .affinity
            .iter()
            .filter(|&(&i, &a)| a > 0.0 && is_video_title(nodes[i as usize].kind))
            .map(|(&i, &a)| (i, a))
            .collect();
        for &(i, a) in &liked {
            *norm.entry(i).or_insert(0.0) += a * a;
        }
        for (x, &(i, a)) in liked.iter().enumerate() {
            for &(j, b) in &liked[x + 1..] {
                let k = (i.min(j), i.max(j));
                *pairs.entry(k).or_insert(0.0) += a * b;
                *overlap.entry(k).or_insert(0) += 1;
            }
        }
    }
    let mut video: Vec<((Ix, Ix), f32)> = pairs
        .into_iter()
        .map(|(k, s)| {
            let n = overlap.get(&k).copied().unwrap_or(0) as f32;
            let d = (norm[&k.0] * norm[&k.1]).sqrt();
            (k, s / d * (n / (n + 2.0)))
        })
        .collect();

    // Listening sessions.
    let mut co: HashMap<(Ix, Ix), f32> = HashMap::new();
    let mut occ: HashMap<Ix, f32> = HashMap::new();
    let mut session: Vec<Ix> = Vec::new();
    let mut flush = |session: &mut Vec<Ix>| {
        for (x, &i) in session.iter().enumerate() {
            *occ.entry(i).or_insert(0.0) += 1.0;
            for (d, &j) in session[x + 1..]
                .iter()
                .take(params.session_window)
                .enumerate()
            {
                if i == j {
                    continue;
                }
                let w = 1.0 / (d as f32 + 1.0);
                *co.entry((i.min(j), i.max(j))).or_insert(0.0) += w;
                // Albums heard back to back.
                if let (Some(a), Some(b)) = (nodes[i as usize].album, nodes[j as usize].album)
                    && a != b
                {
                    *co.entry((a.min(b), a.max(b))).or_insert(0.0) += w * 0.5;
                }
            }
            if let Some(a) = nodes[i as usize].album {
                *occ.entry(a).or_insert(0.0) += 0.5;
            }
        }
        session.clear();
    };
    let gap = chrono::Duration::minutes(params.session_gap_minutes);
    let mut last: Option<(JfId, DateTime<Utc>)> = None;
    for p in plays {
        if nodes[p.item as usize].kind != ItemKind::Audio {
            continue;
        }
        if last.is_none_or(|(u, at)| u != p.user || p.at - at > gap) {
            flush(&mut session);
        }
        last = Some((p.user, p.at));
        if signals::outcome(p, true) > 0.0 {
            session.push(p.item);
        }
    }
    flush(&mut session);
    video.extend(co.into_iter().map(|((i, j), s)| {
        let d = (occ.get(&i).copied().unwrap_or(1.0) * occ.get(&j).copied().unwrap_or(1.0))
            .sqrt()
            .max(1.0);
        // Shrink pairs heard together only once or twice.
        ((i, j), s / d * (s / (s + 1.0)))
    }));

    let mut lists: Vec<Vec<(Ix, f32)>> = vec![Vec::new(); nodes.len()];
    for ((i, j), s) in video {
        if s > 0.0 {
            lists[i as usize].push((j, s));
            lists[j as usize].push((i, s));
        }
    }
    lists
        .into_iter()
        .map(|l| top_k(l, params.neighbours))
        .collect()
}

/// Artist-to-artist similarity from listening sessions.
fn artist_collaborative(
    nodes: &[Node],
    n_artists: usize,
    plays: &[Play],
    params: &Params,
) -> Vec<Vec<(u32, f32)>> {
    let mut co: HashMap<(u32, u32), f32> = HashMap::new();
    let mut occ = vec![0f32; n_artists];
    let gap = chrono::Duration::minutes(params.session_gap_minutes);
    let mut session: Vec<u32> = Vec::new();
    let mut flush = |session: &mut Vec<u32>| {
        for (x, &a) in session.iter().enumerate() {
            occ[a as usize] += 1.0;
            for (d, &b) in session[x + 1..]
                .iter()
                .take(params.session_window * 2)
                .enumerate()
            {
                if a != b {
                    *co.entry((a.min(b), a.max(b))).or_insert(0.0) += 1.0 / (d as f32 + 1.0);
                }
            }
        }
        session.clear();
    };
    let mut last: Option<(JfId, DateTime<Utc>)> = None;
    for p in plays {
        let n = &nodes[p.item as usize];
        if n.kind != ItemKind::Audio {
            continue;
        }
        if last.is_none_or(|(u, at)| u != p.user || p.at - at > gap) {
            flush(&mut session);
        }
        last = Some((p.user, p.at));
        if signals::outcome(p, true) > 0.0
            && let Some(&a) = n.artists.first()
            && session.last() != Some(&a)
        {
            session.push(a);
        }
    }
    flush(&mut session);
    let mut lists: Vec<Vec<(u32, f32)>> = vec![Vec::new(); n_artists];
    for ((a, b), s) in co {
        let d = (occ[a as usize] * occ[b as usize]).sqrt().max(1.0);
        let v = s / d * (s / (s + 1.0));
        lists[a as usize].push((b, v));
        lists[b as usize].push((a, v));
    }
    lists
        .into_iter()
        .map(|l| top_k(l, params.neighbours))
        .collect()
}

fn popularity(
    nodes: &[Node],
    n_artists: usize,
    users: &HashMap<JfId, Taste>,
) -> (Vec<f32>, Vec<f32>) {
    let mut pop = vec![0f32; nodes.len()];
    let mut apop = vec![0f32; n_artists];
    for t in users.values() {
        for (&i, &a) in &t.affinity {
            if a > 0.0 {
                pop[i as usize] += 1.0 + a.min(3.0) * 0.2;
            }
        }
        for (&ar, &a) in &t.artist_affinity {
            if a > 0.0 {
                apop[ar as usize] += 1.0 + a.min(3.0) * 0.2;
            }
        }
    }
    // Scale to 0..1 within each kind.
    let mut max: HashMap<ItemKind, f32> = HashMap::new();
    for (n, &p) in nodes.iter().zip(&pop) {
        let m = max.entry(n.kind).or_insert(0.0);
        *m = m.max(p);
    }
    for (n, p) in nodes.iter().zip(pop.iter_mut()) {
        let m = max[&n.kind];
        if m > 0.0 {
            *p /= m;
        }
    }
    let am = apop.iter().copied().fold(0.0, f32::max);
    if am > 0.0 {
        for p in &mut apop {
            *p /= am;
        }
    }
    (pop, apop)
}
