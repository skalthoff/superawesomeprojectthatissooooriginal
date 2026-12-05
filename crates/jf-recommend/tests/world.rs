//! ListenBrainz data: artists that listeners worldwide play together are
//! alike, even when nothing on this server links them.

use std::collections::HashMap;

use chrono::{Duration, TimeZone, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_recommend::{ItemInput, MixSeed, Model, Params, Scope, Snapshot, WorldInput};

const MIN: i64 = 60 * 10_000_000;

fn id(name: &str) -> JfId {
    JfId::for_item("test", name, false)
}

fn mbid(k: usize) -> String {
    format!("00000000-0000-0000-0000-{k:012}")
}

/// Ten artists, each with its own genre and MusicBrainz id.
fn library() -> Vec<ItemInput> {
    let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
    let mut items = Vec::new();
    for k in 0..10 {
        let artist = format!("Artist {k}");
        items.push(ItemInput {
            provider_ids: vec![("MusicBrainzArtist".into(), mbid(k))],
            ..ItemInput::new(id(&artist), ItemKind::MusicArtist, &artist)
        });
        let album = format!("{artist} album");
        items.push(ItemInput {
            album_artists: vec![artist.clone()],
            genres: vec![format!("genre {k}")],
            ..ItemInput::new(id(&album), ItemKind::MusicAlbum, &album)
        });
        for t in 0..10 {
            let track = format!("{artist} {t}");
            items.push(ItemInput {
                parent_id: Some(id(&album)),
                artists: vec![artist.clone()],
                genres: vec![format!("genre {k}")],
                run_time_ticks: Some(4 * MIN),
                created_at: now - Duration::days(100),
                ..ItemInput::new(id(&track), ItemKind::Audio, &track)
            });
        }
    }
    items
}

fn mix_artists(world: WorldInput) -> HashMap<String, usize> {
    let m = Model::build(
        Snapshot {
            items: library(),
            world,
            ..Snapshot::default()
        },
        Params::default(),
        Utc::now(),
    );
    let mix = m.instant_mix(&MixSeed::Item(id("Artist 0")), &Scope::default(), 30, 1);
    let mut by: HashMap<String, usize> = HashMap::new();
    for t in mix {
        let name = (0..10)
            .find(|k| (0..10).any(|n| id(&format!("Artist {k} {n}")) == t))
            .map(|k| format!("Artist {k}"))
            .unwrap();
        *by.entry(name).or_default() += 1;
    }
    by
}

#[test]
fn artists_played_together_worldwide_join_a_radio() {
    let without = mix_artists(WorldInput::default());
    assert_eq!(
        without.get("Artist 7").copied().unwrap_or(0),
        0,
        "{without:?}"
    );

    let world = WorldInput {
        similar_artists: vec![(mbid(0), mbid(7), 1.0), (mbid(0), mbid(3), 0.6)],
        artist_listeners: vec![(mbid(7), 50_000), (mbid(3), 10)],
        recording_listeners: Vec::new(),
    };
    let with = mix_artists(world);
    assert!(with.get("Artist 7").copied().unwrap_or(0) >= 3, "{with:?}");
    assert!(with.get("Artist 3").copied().unwrap_or(0) >= 1, "{with:?}");
    let others: usize = with
        .iter()
        .filter(|(a, _)| !["Artist 0", "Artist 7", "Artist 3"].contains(&a.as_str()))
        .map(|(_, n)| n)
        .sum();
    assert!(
        others < with["Artist 7"],
        "unrelated artists outnumber the similar one: {with:?}"
    );
}
