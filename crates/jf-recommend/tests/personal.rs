//! Personal mixes (My Mix, Daily Discovery, New Arrivals) on a small made-up library.

use std::collections::HashSet;

use chrono::{Duration, TimeZone, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_recommend::{
    EventInput, EventKind, ItemInput, Model, Params, PersonalMixKind, PersonalMixOptions, Scope,
    Snapshot,
};

const MIN: i64 = 60 * 10_000_000;

fn id(name: &str) -> JfId {
    JfId::for_item("test", name, false)
}

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 20, 0, 0).unwrap()
}

#[derive(Default)]
struct Lib {
    items: Vec<ItemInput>,
}

impl Lib {
    fn album(
        &mut self,
        artist: &str,
        genre: &str,
        album: &str,
        tracks: usize,
        added_days_ago: i64,
    ) {
        let created = now() - Duration::days(added_days_ago);
        self.items.push(ItemInput {
            album_artists: vec![artist.to_owned()],
            genres: vec![genre.to_owned()],
            library_id: Some(id("music")),
            created_at: created,
            ..ItemInput::new(id(album), ItemKind::MusicAlbum, album)
        });
        for t in 0..tracks {
            let track = format!("{album}-{t}");
            self.items.push(ItemInput {
                parent_id: Some(id(album)),
                artists: vec![artist.to_owned()],
                genres: vec![genre.to_owned()],
                run_time_ticks: Some(4 * MIN),
                library_id: Some(id("music")),
                created_at: created,
                ..ItemInput::new(id(&track), ItemKind::Audio, &track)
            });
        }
    }

    fn artist(&mut self, name: &str, genre: &str) {
        self.items.push(ItemInput {
            library_id: Some(id("music")),
            ..ItemInput::new(id(name), ItemKind::MusicArtist, name)
        });
        for a in 0..3 {
            self.album(name, genre, &format!("{name} {a}"), 8, 400);
        }
    }

    fn artist_of(&self, track: JfId) -> String {
        let t = self.items.iter().find(|i| i.id == track).unwrap();
        t.artists[0].clone()
    }
}

const ELECTRONIC: [&str; 5] = [
    "Boards of Canada",
    "Aphex Twin",
    "Autechre",
    "Four Tet",
    "Burial",
];
const FOLK: [&str; 4] = [
    "Nick Drake",
    "Joni Mitchell",
    "Vashti Bunyan",
    "Sibylle Baier",
];
const METAL: [&str; 3] = ["Slayer", "Megadeth", "Sepultura"];

fn library() -> Lib {
    let mut lib = Lib::default();
    for a in ELECTRONIC {
        lib.artist(a, "Electronic");
    }
    for a in FOLK {
        lib.artist(a, "Folk");
    }
    for a in METAL {
        lib.artist(a, "Metal");
    }
    lib
}

/// Two corners of taste: electronic and folk, heard in separate sessions.
fn history(me: JfId) -> Vec<EventInput> {
    let mut events = Vec::new();
    let mut at = now() - Duration::days(40);
    let sessions: [&[&str]; 2] = [
        &["Boards of Canada", "Aphex Twin"],
        &["Nick Drake", "Joni Mitchell"],
    ];
    for day in 0..30 {
        for t in 0..6 {
            let artist = sessions[day % 2][t % 2];
            let track = format!("{artist} {}-{}", t % 3, (day / 2) % 8);
            events.push(EventInput {
                user_id: me,
                item_id: id(&track),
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

fn build(lib: &Lib, me: JfId) -> Model {
    Model::build(
        Snapshot {
            items: lib.items.clone(),
            events: history(me),
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    )
}

#[test]
fn my_mixes_split_taste_into_corners_without_repeats() {
    let lib = library();
    let me = id("me");
    let m = build(&lib, me);
    assert_eq!(m.music_listeners(), vec![me]);
    let mixes = m.personal_mixes(me, &Scope::default(), &PersonalMixOptions::default(), 1);
    let my: Vec<_> = mixes
        .iter()
        .filter(|x| matches!(x.kind, PersonalMixKind::MyMix(_)))
        .collect();
    assert!(
        my.len() >= 2,
        "{:?}",
        mixes.iter().map(|x| x.title()).collect::<Vec<_>>()
    );

    let mut seen = HashSet::new();
    let mut corners = Vec::new();
    for mix in &my {
        assert!(
            mix.tracks.len() >= 20,
            "{} has {}",
            mix.title(),
            mix.tracks.len()
        );
        for t in &mix.tracks {
            assert!(seen.insert(*t), "a track is in two mixes");
        }
        let artists: Vec<String> = mix.tracks.iter().map(|&t| lib.artist_of(t)).collect();
        assert!(
            !artists.iter().any(|a| METAL.contains(&a.as_str())),
            "{artists:?}"
        );
        let electronic = artists
            .iter()
            .filter(|a| ELECTRONIC.contains(&a.as_str()))
            .count();
        let folk = artists
            .iter()
            .filter(|a| FOLK.contains(&a.as_str()))
            .count();
        // Each mix keeps to one corner.
        assert!(
            electronic == 0 || folk == 0 || electronic.max(folk) >= 4 * electronic.min(folk),
            "{} mixes corners: {artists:?}",
            mix.title()
        );
        corners.push(if electronic > folk {
            "electronic"
        } else {
            "folk"
        });
    }
    assert!(corners.contains(&"electronic") && corners.contains(&"folk"));
    // Mixes are named after their artists.
    assert!(
        my[0].title().starts_with("My Mix 1 \u{b7} "),
        "{}",
        my[0].title()
    );
}

#[test]
fn daily_discovery_is_unheard_and_near_the_listener() {
    let lib = library();
    let me = id("me");
    let m = build(&lib, me);
    let played: HashSet<JfId> = history(me).iter().map(|e| e.item_id).collect();
    let mixes = m.personal_mixes(me, &Scope::default(), &PersonalMixOptions::default(), 1);
    let d = mixes
        .iter()
        .find(|x| x.kind == PersonalMixKind::DailyDiscovery)
        .expect("a discovery mix");
    assert_eq!(d.tracks.len(), 25);
    for t in &d.tracks {
        assert!(!played.contains(t), "discovery has a played track");
    }
    let artists: Vec<String> = d.tracks.iter().map(|&t| lib.artist_of(t)).collect();
    assert!(
        !artists.iter().any(|a| METAL.contains(&a.as_str())),
        "{artists:?}"
    );
    // Artists the listener never played but sit next to their favourites.
    assert!(
        artists.iter().any(|a| [
            "Autechre",
            "Four Tet",
            "Burial",
            "Vashti Bunyan",
            "Sibylle Baier"
        ]
        .contains(&a.as_str())),
        "{artists:?}"
    );
    // A different day gives a different discovery.
    let other = m.personal_mixes(me, &Scope::default(), &PersonalMixOptions::default(), 2);
    let d2 = other
        .iter()
        .find(|x| x.kind == PersonalMixKind::DailyDiscovery)
        .unwrap();
    assert_ne!(d.tracks, d2.tracks);
    // The same day gives the same mixes, however often they're built.
    for _ in 0..5 {
        let again = m.personal_mixes(me, &Scope::default(), &PersonalMixOptions::default(), 1);
        let a: Vec<_> = again.iter().map(|x| &x.tracks).collect();
        let b: Vec<_> = mixes.iter().map(|x| &x.tracks).collect();
        assert_eq!(a, b);
    }
}

#[test]
fn new_arrivals_are_recent_albums_from_artists_the_listener_cares_about() {
    let mut lib = library();
    lib.album("Burial", "Electronic", "Burial new", 6, 5);
    lib.album("Megadeth", "Metal", "Megadeth new", 6, 3);
    lib.album("Boards of Canada", "Electronic", "BoC old reissue", 6, 90);
    let me = id("me");
    let m = build(&lib, me);
    let mixes = m.personal_mixes(me, &Scope::default(), &PersonalMixOptions::default(), 1);
    let n = mixes
        .iter()
        .find(|x| x.kind == PersonalMixKind::NewArrivals)
        .expect("new arrivals");
    let albums: HashSet<String> = n
        .tracks
        .iter()
        .map(|t| {
            let it = lib.items.iter().find(|i| i.id == *t).unwrap();
            it.name.rsplit_once('-').unwrap().0.to_owned()
        })
        .collect();
    assert_eq!(albums, HashSet::from(["Burial new".to_owned()]));
    assert_eq!(n.tracks.len(), 2);
}

#[test]
fn no_history_no_mixes() {
    let lib = library();
    let m = Model::build(
        Snapshot {
            items: lib.items.clone(),
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    assert!(m.music_listeners().is_empty());
    assert!(
        m.personal_mixes(
            id("me"),
            &Scope::default(),
            &PersonalMixOptions::default(),
            1
        )
        .is_empty()
    );
}
