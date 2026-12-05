//! Audio embeddings: tracks that sound alike find each other even when no
//! tag, genre or play links them.

use std::collections::HashMap;

use chrono::{Duration, TimeZone, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_recommend::{
    EventInput, EventKind, ItemInput, MixSeed, Model, Params, PersonalMixKind, PersonalMixOptions,
    SOUND_DIMS, Scope, Snapshot, shrink_embedding,
};

const MIN: i64 = 60 * 10_000_000;
const WIDTH: usize = 1280;

fn id(name: &str) -> JfId {
    JfId::for_item("test", name, false)
}

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 20, 0, 0).unwrap()
}

/// A seeded normal-ish source (sum of uniforms), so tests are repeatable.
struct Rand(u64);

impl Rand {
    fn uniform(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 40) as f32 / (1u64 << 24) as f32) - 0.5
    }
    fn normal(&mut self) -> f32 {
        (0..6).map(|_| self.uniform()).sum::<f32>()
    }
    fn vector(&mut self) -> Vec<f32> {
        (0..WIDTH).map(|_| self.normal()).collect()
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let d: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    d / (na * nb)
}

/// Artists, each with its own genre so metadata links none of them. The
/// "Dream" ones sound alike, and so do the "Harsh" ones.
fn artists() -> Vec<(String, String, usize)> {
    let mut out = Vec::new();
    for k in 0..8 {
        out.push((format!("Dream {k}"), format!("Dream genre {k}"), 0));
        out.push((format!("Harsh {k}"), format!("Harsh genre {k}"), 1));
    }
    out
}

fn library(with_sound: bool) -> Vec<ItemInput> {
    let mut r = Rand(7);
    // Every track shares a big common part, as real embeddings do; centring
    // has to take it out for the styles to show.
    let common = r.vector().into_iter().map(|x| x * 3.0).collect::<Vec<_>>();
    let styles = [r.vector(), r.vector()];
    let mut items = Vec::new();
    for (artist, genre, style) in artists() {
        let (artist, genre) = (artist.as_str(), genre.as_str());
        items.push(ItemInput {
            library_id: Some(id("music")),
            ..ItemInput::new(id(artist), ItemKind::MusicArtist, artist)
        });
        for a in 0..2 {
            let album = format!("{artist} {a}");
            items.push(ItemInput {
                album_artists: vec![artist.to_owned()],
                genres: vec![genre.to_owned()],
                library_id: Some(id("music")),
                created_at: now() - Duration::days(400),
                ..ItemInput::new(id(&album), ItemKind::MusicAlbum, &album)
            });
            for t in 0..10 {
                let track = format!("{album}-{t}");
                let embedding = with_sound.then(|| {
                    let noise = r.vector();
                    let v: Vec<f32> = common
                        .iter()
                        .zip(&styles[style])
                        .zip(&noise)
                        .map(|((c, s), n)| c + s + 0.6 * n)
                        .collect();
                    shrink_embedding(v)
                });
                items.push(ItemInput {
                    parent_id: Some(id(&album)),
                    artists: vec![artist.to_owned()],
                    genres: vec![genre.to_owned()],
                    run_time_ticks: Some(4 * MIN),
                    library_id: Some(id("music")),
                    created_at: now() - Duration::days(400),
                    embedding,
                    ..ItemInput::new(id(&track), ItemKind::Audio, &track)
                });
            }
        }
    }
    items
}

/// The listener plays only Dream 0, album 0, every day.
fn history(me: JfId) -> Vec<EventInput> {
    let mut events = Vec::new();
    let mut at = now() - Duration::days(30);
    for _day in 0..25 {
        for t in 0..5 {
            events.push(EventInput {
                user_id: me,
                item_id: id(&format!("Dream 0 0-{t}")),
                play_session_id: None,
                kind: EventKind::Stop,
                position_ticks: Some(4 * MIN),
                duration_ticks: None,
                at,
            });
            at += Duration::minutes(4);
        }
        at += Duration::hours(23);
    }
    events
}

fn build(with_sound: bool, me: JfId) -> (Model, HashMap<JfId, String>) {
    let items = library(with_sound);
    let artist_of = items
        .iter()
        .filter(|i| i.kind == ItemKind::Audio)
        .map(|i| (i.id, i.artists[0].clone()))
        .collect();
    let m = Model::build(
        Snapshot {
            items,
            events: history(me),
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    (m, artist_of)
}

fn count(tracks: &[JfId], artist_of: &HashMap<JfId, String>, prefix: &str) -> usize {
    tracks
        .iter()
        .filter(|t| artist_of[t].starts_with(prefix) && artist_of[t] != "Dream 0")
        .count()
}

#[test]
fn shrinking_keeps_cosines() {
    let mut r = Rand(11);
    let mut worst = 0f32;
    for k in 0..40 {
        let a = r.vector();
        // Pairs from unrelated to near copies.
        let mix = k as f32 / 40.0;
        let b: Vec<f32> = a
            .iter()
            .zip(r.vector())
            .map(|(x, y)| mix * x + (1.0 - mix) * y)
            .collect();
        let before = cosine(&a, &b);
        let (sa, sb) = (shrink_embedding(a), shrink_embedding(b));
        assert_eq!(sa.len(), SOUND_DIMS);
        worst = worst.max((cosine(&sa, &sb) - before).abs());
    }
    assert!(worst < 0.25, "shrinking moved a cosine by {worst}");
    // Narrow vectors pass through untouched.
    assert_eq!(shrink_embedding(vec![1.0, 2.0]), vec![1.0, 2.0]);
}

#[test]
fn instant_mix_finds_tracks_that_sound_alike() {
    let me = id("me");
    let seed = MixSeed::Item(id("Dream 0 1-3"));
    let scope = Scope {
        user: Some(me),
        libraries: None,
    };

    let (m, artist_of) = build(true, me);
    let mix = m.instant_mix(&seed, &scope, 20, 1);
    let alike = count(&mix, &artist_of, "Dream");
    let harsh = count(&mix, &artist_of, "Harsh");
    assert!(
        alike >= 10 && harsh <= 3,
        "sound-alike {alike}, harsh {harsh}: {:?}",
        mix.iter().map(|t| &artist_of[t]).collect::<Vec<_>>()
    );

    // Without embeddings nothing links the two dreamy artists.
    let (m, artist_of) = build(false, me);
    let mix = m.instant_mix(&seed, &scope, 20, 1);
    assert!(
        count(&mix, &artist_of, "Dream") < alike,
        "{:?}",
        mix.iter().map(|t| &artist_of[t]).collect::<Vec<_>>()
    );
}

#[test]
fn discovery_probes_new_artists_that_sound_like_favourites() {
    let me = id("me");
    let (m, artist_of) = build(true, me);
    let mixes = m.personal_mixes(me, &Scope::default(), &PersonalMixOptions::default(), 1);
    let d = mixes
        .iter()
        .find(|x| x.kind == PersonalMixKind::DailyDiscovery)
        .expect("a discovery mix");
    let alike = count(&d.tracks, &artist_of, "Dream");
    let harsh = count(&d.tracks, &artist_of, "Harsh");
    assert!(
        alike >= 10 && harsh == 0,
        "sound-alike {alike}, harsh {harsh}: {:?}",
        d.tracks.iter().map(|t| &artist_of[t]).collect::<Vec<_>>()
    );

    // Without embeddings there's nothing to probe with.
    let (m, artist_of) = build(false, me);
    let mixes = m.personal_mixes(me, &Scope::default(), &PersonalMixOptions::default(), 1);
    let alike_without = mixes
        .iter()
        .find(|x| x.kind == PersonalMixKind::DailyDiscovery)
        .map_or(0, |d| count(&d.tracks, &artist_of, "Dream"));
    assert!(alike_without < alike);
}
