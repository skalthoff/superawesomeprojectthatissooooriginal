//! Taste from linked Spotify/Tidal accounts: good mixes from day one, with
//! nothing played on this server yet.

use chrono::{TimeZone, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_recommend::{
    ItemInput, Model, Params, PersonalMixKind, PersonalMixOptions, Scope, Snapshot, StreamingSignal,
};

const MIN: i64 = 60 * 10_000_000;

fn id(name: &str) -> JfId {
    JfId::for_item("test", name, false)
}

/// Twelve artists in three genres; only some have an artist item.
fn library() -> Vec<ItemInput> {
    let mut items = Vec::new();
    for (k, genre) in [
        "Jazz", "Jazz", "Jazz", "Jazz", "Techno", "Techno", "Techno", "Techno", "Polka", "Polka",
        "Polka", "Polka",
    ]
    .iter()
    .enumerate()
    {
        let artist = format!("{genre} Artist {k}");
        if k % 2 == 0 {
            items.push(ItemInput::new(id(&artist), ItemKind::MusicArtist, &artist));
        }
        for al in 0..2 {
            let album = format!("{artist} album {al}");
            items.push(ItemInput {
                album_artists: vec![artist.clone()],
                genres: vec![(*genre).to_owned()],
                ..ItemInput::new(id(&album), ItemKind::MusicAlbum, &album)
            });
            for t in 0..8 {
                let track = format!("{album} {t}");
                items.push(ItemInput {
                    parent_id: Some(id(&album)),
                    artists: vec![artist.clone()],
                    genres: vec![(*genre).to_owned()],
                    run_time_ticks: Some(4 * MIN),
                    ..ItemInput::new(id(&track), ItemKind::Audio, &track)
                });
            }
        }
    }
    items
}

fn signal(me: JfId, kind: &str, rank: i64, item: Option<&str>, artist: &str) -> StreamingSignal {
    StreamingSignal {
        user: me,
        kind: kind.into(),
        rank,
        item: item.map(id),
        artist: artist.into(),
        confidence: 1.0,
        at: None,
    }
}

#[test]
fn a_linked_account_alone_makes_mixes_in_its_taste() {
    let me = id("me");
    let mut streaming = Vec::new();
    // Top tracks matched to the library, from two jazz artists.
    for t in 0..6 {
        streaming.push(signal(
            me,
            "top_tracks_short",
            t,
            Some(&format!("Jazz Artist 0 album 0 {t}")),
            "Jazz Artist 0",
        ));
        streaming.push(signal(
            me,
            "saved",
            t,
            Some(&format!("Jazz Artist 2 album 1 {t}")),
            "Jazz Artist 2",
        ));
    }
    // A top artist with no artist item and no matched tracks: by name only,
    // in a different case.
    streaming.push(signal(me, "top_artists_medium", 0, None, "jazz artist 1"));
    // Followed techno artist that has an artist item.
    streaming.push(signal(
        me,
        "top_artists_short",
        1,
        Some("Techno Artist 4"),
        "Techno Artist 4",
    ));
    // A collaboration nobody has as one artist: each half counts.
    streaming.push(signal(me, "saved", 2, None, "Nobody Else, Jazz Artist 3"));
    // Unknown kinds and unmatched names are ignored.
    streaming.push(signal(
        me,
        "something_new",
        0,
        Some("Polka Artist 8"),
        "Polka Artist 8",
    ));
    streaming.push(signal(me, "saved", 0, None, "Nobody Here"));

    let m = Model::build(
        Snapshot {
            items: library(),
            streaming,
            ..Snapshot::default()
        },
        Params::default(),
        Utc.with_ymd_and_hms(2026, 12, 5, 12, 0, 0).unwrap(),
    );
    assert_eq!(m.music_listeners(), vec![me]);
    let mixes = m.personal_mixes(me, &Scope::default(), &PersonalMixOptions::default(), 1);
    let tracks: Vec<JfId> = mixes
        .iter()
        .filter(|x| matches!(x.kind, PersonalMixKind::MyMix(_)))
        .flat_map(|x| x.tracks.clone())
        .collect();
    assert!(tracks.len() >= 20, "{mixes:?}");
    let is = |prefix: &str, t: &JfId| {
        (0..12).any(|k| {
            let name = [
                "Jazz", "Jazz", "Jazz", "Jazz", "Techno", "Techno", "Techno", "Techno", "Polka",
                "Polka", "Polka", "Polka",
            ][k];
            name == prefix
                && (0..2).any(|al| {
                    (0..8).any(|n| id(&format!("{name} Artist {k} album {al} {n}")) == *t)
                })
        })
    };
    let polka = tracks.iter().filter(|t| is("Polka", t)).count();
    let jazz = tracks.iter().filter(|t| is("Jazz", t)).count();
    assert_eq!(polka, 0, "nothing said polka");
    let techno = tracks.iter().filter(|t| is("Techno", t)).count();
    // Two corners: lots of jazz, and the techno top artist.
    assert!(
        jazz >= tracks.len() / 3 && techno > 0,
        "jazz {jazz}, techno {techno} of {}",
        tracks.len()
    );
    // The name-only artist made it in.
    let artist1 = tracks
        .iter()
        .filter(|t| {
            (0..2).any(|al| (0..8).any(|n| id(&format!("Jazz Artist 1 album {al} {n}")) == **t))
        })
        .count();
    assert!(artist1 > 0);
    let artist3 = tracks
        .iter()
        .filter(|t| {
            (0..2).any(|al| (0..8).any(|n| id(&format!("Jazz Artist 3 album {al} {n}")) == **t))
        })
        .count();
    assert!(artist3 > 0, "the collaboration's known artist counts");
}
