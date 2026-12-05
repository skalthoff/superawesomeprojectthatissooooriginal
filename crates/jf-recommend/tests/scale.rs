//! A kenmore-sized library: build time and query latency.
//!
//! Run with `cargo test --release -p jf-recommend --test scale -- --ignored --nocapture`.

use std::time::Instant;

use chrono::{Duration, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_recommend::{
    EventInput, EventKind, ItemInput, MixSeed, Model, Params, PersonalMixOptions, Scope, Snapshot,
    shrink_embedding,
};

const MIN: i64 = 60 * 10_000_000;

struct Lcg(u64);
impl Lcg {
    fn next(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        ((self.0 >> 33) as usize) % n
    }
}

#[test]
#[ignore = "slow; a benchmark"]
fn kenmore_sized_library() {
    let mut r = Lcg(42);
    let genres = 120;
    let mut items = Vec::new();
    let mut tracks = Vec::new();
    let now = Utc::now();
    let mut shrink_time = std::time::Duration::ZERO;
    // 5,662 artists, ~20,100 albums, ~157,700 tracks.
    for a in 0..5662 {
        let artist = format!("artist {a}");
        let g = format!("genre {}", r.next(genres));
        // Every track carries a full-width audio embedding, shrunk as the
        // service does when it reads them.
        let style: Vec<f32> = (0..1280).map(|_| r.next(1000) as f32 / 1000.0).collect();
        items.push(ItemInput::new(
            JfId::new_random(),
            ItemKind::MusicArtist,
            &artist,
        ));
        for al in 0..(1 + r.next(6)) {
            let album = JfId::new_random();
            items.push(ItemInput {
                album_artists: vec![artist.clone()],
                genres: vec![g.clone()],
                production_year: Some(1960 + r.next(65) as i32),
                ..ItemInput::new(album, ItemKind::MusicAlbum, format!("{artist} {al}"))
            });
            for t in 0..(4 + r.next(8)) {
                let id = JfId::new_random();
                tracks.push(id);
                let full: Vec<f32> = style
                    .iter()
                    .map(|x| x + r.next(1000) as f32 / 2000.0)
                    .collect();
                let t0 = Instant::now();
                let embedding = Some(shrink_embedding(full));
                shrink_time += t0.elapsed();
                items.push(ItemInput {
                    parent_id: Some(album),
                    embedding,
                    artists: vec![artist.clone()],
                    run_time_ticks: Some((2 + r.next(6) as i64) * MIN),
                    ..ItemInput::new(id, ItemKind::Audio, format!("{artist} {al}-{t}"))
                });
            }
        }
    }
    let mut movies = Vec::new();
    for m in 0..475 {
        let id = JfId::new_random();
        movies.push(id);
        items.push(ItemInput {
            genres: vec![format!("g{}", r.next(20)), format!("g{}", r.next(20))],
            people: (0..6)
                .map(|k| {
                    let kind = if k == 0 { "Director" } else { "Actor" };
                    (kind.to_owned(), format!("person {}", r.next(1500)))
                })
                .collect(),
            run_time_ticks: Some(110 * MIN),
            ..ItemInput::new(id, ItemKind::Movie, format!("movie {m}"))
        });
    }
    println!("{} items, {} tracks", items.len(), tracks.len());
    println!("shrinking embeddings: {shrink_time:?}");

    let mut events = Vec::new();
    // 3 music users, ~60k listens each, in sessions.
    for u in 0..3 {
        let user = JfId::new_random();
        let mut at = now - Duration::days(700);
        for _ in 0..3000 {
            let start = r.next(tracks.len() - 30);
            for k in 0..20 {
                let t = tracks[start + k + r.next(10)];
                let played = if r.next(5) == 0 { 0 } else { 4 };
                events.push(EventInput {
                    user_id: user,
                    item_id: t,
                    play_session_id: None,
                    kind: if played == 0 {
                        EventKind::Skip
                    } else {
                        EventKind::Stop
                    },
                    position_ticks: Some(played * MIN + 1),
                    duration_ticks: None,
                    at,
                });
                at += Duration::minutes(4);
            }
            at += Duration::hours(5 + u);
        }
    }
    // 17 video users, 38k plays between them.
    for _ in 0..17 {
        let user = JfId::new_random();
        for k in 0..(38_000 / 17) {
            events.push(EventInput {
                user_id: user,
                item_id: movies[r.next(movies.len())],
                play_session_id: None,
                kind: EventKind::Stop,
                position_ticks: Some(100 * MIN),
                duration_ticks: None,
                at: now - Duration::hours(k as i64),
            });
        }
    }
    println!("{} events", events.len());
    let music_user = events[0].user_id;

    let t = Instant::now();
    let m = Model::build(
        Snapshot {
            items,
            events,
            ..Snapshot::default()
        },
        Params::default(),
        now,
    );
    let build = t.elapsed();
    println!("build: {build:?}");

    let scope = Scope {
        user: Some(music_user),
        libraries: None,
    };
    let t = Instant::now();
    for k in 0..20 {
        let mix = m.instant_mix(&MixSeed::Item(tracks[k * 997]), &scope, 200, k as u64);
        assert!(mix.len() >= 100, "{}", mix.len());
    }
    println!("instant mix (200 tracks): {:?} each", t.elapsed() / 20);
    let t = Instant::now();
    for k in 0..20 {
        let s = m.similar(tracks[k * 991], &scope, 20);
        assert!(!s.is_empty());
    }
    println!("similar track: {:?} each", t.elapsed() / 20);
    let t = Instant::now();
    let s = m.suggestions(&[ItemKind::MusicAlbum], &scope, 20);
    assert!(!s.is_empty());
    println!("album suggestions: {:?}", t.elapsed());
    let t = Instant::now();
    let s = m.similar(movies[3], &Scope::default(), 12);
    assert!(!s.is_empty());
    println!("similar movie: {:?}", t.elapsed());
    let t = Instant::now();
    let mixes = m.personal_mixes(music_user, &scope, &PersonalMixOptions::default(), 1);
    assert!(mixes.len() >= 2, "{}", mixes.len());
    println!(
        "personal mixes ({}): {:?}",
        mixes
            .iter()
            .map(|x| x.title())
            .collect::<Vec<_>>()
            .join(" | "),
        t.elapsed()
    );
    assert!(build.as_secs() < 60);
}
