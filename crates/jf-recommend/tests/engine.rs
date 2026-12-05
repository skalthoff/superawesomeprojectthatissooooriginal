//! End-to-end behaviour of the recommender on small made-up libraries.

use chrono::{Duration, TimeZone, Utc};
use jf_core::id::JfId;
use jf_core::item::ItemKind;
use jf_recommend::{
    EventInput, EventKind, ItemInput, MixSeed, Model, Params, RecommendationKind, Scope, Snapshot,
    UserDataInput,
};

const MIN: i64 = 60 * 10_000_000;

fn id(name: &str) -> JfId {
    JfId::for_item("test", name, false)
}

fn movie(name: &str, genres: &[&str], director: &str, actors: &[&str]) -> ItemInput {
    let mut people = vec![("Director".to_owned(), director.to_owned())];
    people.extend(actors.iter().map(|a| ("Actor".to_owned(), (*a).to_owned())));
    ItemInput {
        genres: genres.iter().map(|s| (*s).to_owned()).collect(),
        people,
        run_time_ticks: Some(100 * MIN),
        library_id: Some(id("movies")),
        ..ItemInput::new(id(name), ItemKind::Movie, name)
    }
}

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 20, 0, 0).unwrap()
}

/// A finished play `days_ago`, in its own session.
fn watched(user: JfId, item: &str, days_ago: i64) -> EventInput {
    EventInput {
        user_id: user,
        item_id: id(item),
        play_session_id: Some(format!("{item}-{days_ago}-{user:?}")),
        kind: EventKind::Finish,
        position_ticks: None,
        duration_ticks: None,
        at: now() - Duration::days(days_ago),
    }
}

fn names(m: &[JfId], items: &[ItemInput]) -> Vec<String> {
    m.iter()
        .map(|i| items.iter().find(|it| it.id == *i).unwrap().name.clone())
        .collect()
}

fn movie_library() -> Vec<ItemInput> {
    vec![
        movie(
            "Arrival",
            &["Science Fiction", "Drama"],
            "Denis Villeneuve",
            &["Amy Adams"],
        ),
        movie(
            "Dune",
            &["Science Fiction", "Adventure"],
            "Denis Villeneuve",
            &["Timothée Chalamet"],
        ),
        movie(
            "Blade Runner 2049",
            &["Science Fiction", "Drama"],
            "Denis Villeneuve",
            &["Ryan Gosling"],
        ),
        movie(
            "Interstellar",
            &["Science Fiction", "Drama"],
            "Christopher Nolan",
            &["Matthew McConaughey"],
        ),
        movie(
            "Contact",
            &["Science Fiction", "Drama"],
            "Robert Zemeckis",
            &["Jodie Foster"],
        ),
        movie(
            "Notting Hill",
            &["Romance", "Comedy"],
            "Roger Michell",
            &["Julia Roberts"],
        ),
        movie(
            "Love Actually",
            &["Romance", "Comedy"],
            "Richard Curtis",
            &["Hugh Grant"],
        ),
        movie(
            "About Time",
            &["Romance", "Comedy", "Fantasy"],
            "Richard Curtis",
            &["Domhnall Gleeson"],
        ),
        movie(
            "Paddington",
            &["Family", "Comedy"],
            "Paul King",
            &["Ben Whishaw"],
        ),
        movie(
            "Heat",
            &["Crime", "Thriller"],
            "Michael Mann",
            &["Al Pacino"],
        ),
    ]
}

#[test]
fn similar_movies_share_genre_and_director() {
    let items = movie_library();
    let m = Model::build(
        Snapshot {
            items: items.clone(),
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let sim = names(&m.similar(id("Arrival"), &Scope::default(), 3), &items);
    assert_eq!(sim.len(), 3);
    assert!(sim.contains(&"Blade Runner 2049".to_owned()), "{sim:?}");
    assert!(sim.contains(&"Dune".to_owned()), "{sim:?}");
    assert!(!sim.contains(&"Arrival".to_owned()));
    let sim = names(&m.similar(id("Notting Hill"), &Scope::default(), 2), &items);
    assert!(sim.contains(&"Love Actually".to_owned()), "{sim:?}");
}

#[test]
fn people_who_liked_both_make_items_similar() {
    // Heat and Paddington share nothing on paper; four people loved both.
    let items = movie_library();
    let mut events = Vec::new();
    for u in 0..4 {
        let user = id(&format!("user{u}"));
        events.push(watched(user, "Heat", 10 + u));
        events.push(watched(user, "Paddington", 20 + u));
    }
    let m = Model::build(
        Snapshot {
            items: items.clone(),
            events,
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let sim = names(&m.similar(id("Heat"), &Scope::default(), 1), &items);
    assert_eq!(sim, vec!["Paddington"]);
}

#[test]
fn suggestions_follow_taste_and_skip_watched() {
    let items = movie_library();
    let me = id("me");
    let events = vec![watched(me, "Arrival", 3), watched(me, "Interstellar", 30)];
    let m = Model::build(
        Snapshot {
            items: items.clone(),
            events,
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let scope = Scope {
        user: Some(me),
        libraries: None,
    };
    let s = names(&m.suggestions(&[ItemKind::Movie], &scope, 3), &items);
    assert!(!s.contains(&"Arrival".to_owned()));
    assert!(!s.contains(&"Interstellar".to_owned()));
    assert!(
        s.iter()
            .take(2)
            .all(|n| ["Blade Runner 2049", "Dune", "Contact"].contains(&n.as_str())),
        "{s:?}"
    );
}

#[test]
fn abandoned_and_disliked_movies_are_not_suggested_again() {
    let items = movie_library();
    let me = id("me");
    let mut early_stop = watched(me, "Heat", 2);
    early_stop.kind = EventKind::Stop;
    early_stop.position_ticks = Some(2 * MIN);
    let m = Model::build(
        Snapshot {
            items: items.clone(),
            events: vec![early_stop, watched(me, "Arrival", 1)],
            user_data: vec![UserDataInput {
                user_id: me,
                item_id: id("Love Actually"),
                played: false,
                play_count: 0,
                last_played_at: None,
                is_favorite: false,
                rating: Some(1.0),
            }],
            playlists: Vec::new(),
            world: Default::default(),
            streaming: Vec::new(),
        },
        Params::default(),
        now(),
    );
    let scope = Scope {
        user: Some(me),
        libraries: None,
    };
    let s = names(&m.suggestions(&[ItemKind::Movie], &scope, 10), &items);
    assert!(!s.contains(&"Heat".to_owned()), "{s:?}");
    assert!(!s.contains(&"Love Actually".to_owned()), "{s:?}");
    // And similar-item lists for this user leave out what they disliked.
    let sim = names(&m.similar(id("About Time"), &scope, 10), &items);
    assert!(!sim.contains(&"Love Actually".to_owned()), "{sim:?}");
}

#[test]
fn movie_recommendation_rows() {
    let items = movie_library();
    let me = id("me");
    let m = Model::build(
        Snapshot {
            items: items.clone(),
            events: vec![watched(me, "Arrival", 1), watched(me, "Notting Hill", 5)],
            user_data: vec![UserDataInput {
                user_id: me,
                item_id: id("Notting Hill"),
                played: true,
                play_count: 1,
                last_played_at: None,
                is_favorite: true,
                rating: None,
            }],
            playlists: Vec::new(),
            world: Default::default(),
            streaming: Vec::new(),
        },
        Params::default(),
        now(),
    );
    let scope = Scope {
        user: Some(me),
        libraries: None,
    };
    let rows = m.movie_recommendations(&scope, 5, 4);
    assert!(!rows.is_empty());
    let first = &rows[0];
    assert_eq!(first.kind, RecommendationKind::SimilarToRecentlyPlayed);
    assert_eq!(first.baseline_name, "Arrival");
    assert!(
        rows.iter()
            .any(|r| r.kind == RecommendationKind::SimilarToLikedItem
                && r.baseline_name == "Notting Hill")
    );
    let director = rows
        .iter()
        .find(|r| r.kind == RecommendationKind::HasDirectorFromRecentlyPlayed)
        .expect("a director row");
    assert_eq!(director.baseline_name, "Denis Villeneuve");
    assert_eq!(
        names(&director.items, &items).len(),
        2,
        "Dune and Blade Runner, not Arrival"
    );
    for r in &rows {
        assert!(!r.items.contains(&id("Arrival")));
        assert!(!r.items.contains(&id("Notting Hill")));
    }
}

#[test]
fn library_access_is_respected() {
    let mut items = movie_library();
    items[1].library_id = Some(id("kids-only")); // Dune
    let m = Model::build(
        Snapshot {
            items: items.clone(),
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let libs = [id("movies")];
    let scope = Scope {
        user: None,
        libraries: Some(&libs),
    };
    let sim = m.similar(id("Arrival"), &scope, 10);
    assert!(!sim.contains(&id("Dune")));
}

#[test]
fn episodes_stand_for_their_series() {
    let lib = Some(id("tv"));
    let series = |n: &str, g: &[&str]| ItemInput {
        genres: g.iter().map(|s| (*s).to_owned()).collect(),
        library_id: lib,
        ..ItemInput::new(id(n), ItemKind::Series, n)
    };
    let items = vec![
        series("The Expanse", &["Science Fiction", "Drama"]),
        series("Battlestar Galactica", &["Science Fiction", "Drama"]),
        series("Parks and Recreation", &["Comedy"]),
        ItemInput {
            series_id: Some(id("The Expanse")),
            parent_id: Some(id("The Expanse")),
            library_id: lib,
            ..ItemInput::new(id("expanse-1x01"), ItemKind::Episode, "Dulcinea")
        },
    ];
    let m = Model::build(
        Snapshot {
            items: items.clone(),
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let sim = names(&m.similar(id("expanse-1x01"), &Scope::default(), 1), &items);
    assert_eq!(sim, vec!["Battlestar Galactica"]);
}

// ---- Music ----

struct Lib {
    items: Vec<ItemInput>,
}

impl Lib {
    fn new() -> Self {
        Self { items: Vec::new() }
    }

    fn artist(&mut self, name: &str, genre: &str, albums: usize, tracks: usize) {
        self.items.push(ItemInput {
            library_id: Some(id("music")),
            ..ItemInput::new(id(name), ItemKind::MusicArtist, name)
        });
        for a in 0..albums {
            let album = format!("{name} album {a}");
            self.items.push(ItemInput {
                album_artists: vec![name.to_owned()],
                genres: vec![genre.to_owned()],
                production_year: Some(1990 + a as i32),
                library_id: Some(id("music")),
                ..ItemInput::new(id(&album), ItemKind::MusicAlbum, &album)
            });
            for t in 0..tracks {
                let track = format!("{name} {a}-{t}");
                self.items.push(ItemInput {
                    parent_id: Some(id(&album)),
                    artists: vec![name.to_owned()],
                    run_time_ticks: Some(4 * MIN),
                    library_id: Some(id("music")),
                    ..ItemInput::new(id(&track), ItemKind::Audio, &track)
                });
            }
        }
    }

    fn artist_of(&self, track: JfId) -> String {
        let t = self.items.iter().find(|i| i.id == track).unwrap();
        t.artists[0].clone()
    }
}

fn listen(user: JfId, track: &str, at: chrono::DateTime<Utc>, played_min: i64) -> EventInput {
    EventInput {
        user_id: user,
        item_id: id(track),
        play_session_id: None,
        kind: EventKind::Stop,
        position_ticks: Some(played_min * MIN),
        duration_ticks: None,
        at,
    }
}

fn music_library() -> Lib {
    let mut lib = Lib::new();
    for (name, genre) in [
        ("Boards of Canada", "Electronic"),
        ("Aphex Twin", "Electronic"),
        ("Autechre", "Electronic"),
        ("Four Tet", "Electronic"),
        ("Burial", "Electronic"),
        ("Nick Drake", "Folk"),
        ("Joni Mitchell", "Folk"),
        ("Vashti Bunyan", "Folk"),
        ("Slayer", "Metal"),
        ("Megadeth", "Metal"),
    ] {
        lib.artist(name, genre, 3, 8);
    }
    lib
}

#[test]
fn instant_mix_from_a_song_stays_in_its_world_and_is_varied() {
    let lib = music_library();
    let m = Model::build(
        Snapshot {
            items: lib.items.clone(),
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let seed = id("Boards of Canada 0-3");
    let mix = m.instant_mix(&MixSeed::Item(seed), &Scope::default(), 40, 7);
    assert_eq!(mix.len(), 40);
    assert_eq!(mix[0], seed, "the mix starts with the seed song");
    let artists: Vec<String> = mix.iter().map(|&t| lib.artist_of(t)).collect();
    let electronic = [
        "Boards of Canada",
        "Aphex Twin",
        "Autechre",
        "Four Tet",
        "Burial",
    ];
    let in_genre = artists
        .iter()
        .filter(|a| electronic.contains(&a.as_str()))
        .count();
    assert_eq!(in_genre, 40, "{artists:?}");
    // No artist twice within three tracks.
    for w in artists.windows(3) {
        assert!(w[0] != w[1] && w[0] != w[2] && w[1] != w[2], "{artists:?}");
    }
    // Every track at most once.
    let unique: std::collections::HashSet<_> = mix.iter().collect();
    assert_eq!(unique.len(), mix.len());
}

#[test]
fn instant_mix_follows_what_people_play_together() {
    // This listener keeps playing Nick Drake straight after Boards of Canada.
    let lib = music_library();
    let me = id("me");
    let mut events = Vec::new();
    let mut at = now() - Duration::days(20);
    for day in 0..12 {
        for t in 0..4 {
            events.push(listen(
                me,
                &format!("Boards of Canada {}-{t}", day % 3),
                at,
                4,
            ));
            at += Duration::minutes(4);
            events.push(listen(me, &format!("Nick Drake {}-{t}", day % 3), at, 4));
            at += Duration::minutes(4);
        }
        at += Duration::hours(20);
    }
    let m = Model::build(
        Snapshot {
            items: lib.items.clone(),
            events,
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let mix = m.instant_mix(
        &MixSeed::Item(id("Boards of Canada")),
        &Scope::default(),
        30,
        1,
    );
    let artists: Vec<String> = mix.iter().map(|&t| lib.artist_of(t)).collect();
    assert!(artists.iter().any(|a| a == "Nick Drake"), "{artists:?}");
    assert!(!artists.iter().any(|a| a == "Slayer"), "{artists:?}");
    // Similar artists for Boards of Canada now include Nick Drake.
    let sim = m.similar(id("Boards of Canada"), &Scope::default(), 3);
    assert!(sim.contains(&id("Nick Drake")), "{sim:?}");
}

#[test]
fn instant_mix_leaves_out_songs_the_listener_skips() {
    let lib = music_library();
    let me = id("me");
    let mut events = Vec::new();
    let at = now() - Duration::days(2);
    for t in 0..8 {
        // Skipped after a few seconds, several times.
        for k in 0..3 {
            let mut e = listen(me, &format!("Aphex Twin 0-{t}"), at + Duration::hours(k), 0);
            e.position_ticks = Some(5 * 10_000_000);
            e.kind = EventKind::Skip;
            events.push(e);
        }
    }
    let m = Model::build(
        Snapshot {
            items: lib.items.clone(),
            events,
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let scope = Scope {
        user: Some(me),
        libraries: None,
    };
    let mix = m.instant_mix(&MixSeed::Genre("electronic".into()), &scope, 60, 3);
    assert!(!mix.is_empty());
    for t in 0..8 {
        assert!(!mix.contains(&id(&format!("Aphex Twin 0-{t}"))));
    }
    let artists: Vec<String> = mix.iter().map(|&t| lib.artist_of(t)).collect();
    assert!(
        artists.iter().all(|a| a != "Slayer" && a != "Nick Drake"),
        "{artists:?}"
    );
}

#[test]
fn album_and_artist_mixes_and_similar_albums() {
    let lib = music_library();
    let m = Model::build(
        Snapshot {
            items: lib.items.clone(),
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let mix = m.instant_mix(
        &MixSeed::Item(id("Slayer album 1")),
        &Scope::default(),
        20,
        9,
    );
    assert!(!mix.is_empty());
    let artists: Vec<String> = mix.iter().map(|&t| lib.artist_of(t)).collect();
    assert!(
        artists.iter().all(|a| a == "Slayer" || a == "Megadeth"),
        "{artists:?}"
    );

    let sim = m.similar(id("Joni Mitchell album 0"), &Scope::default(), 4);
    let sim_items: Vec<&ItemInput> = sim
        .iter()
        .map(|s| lib.items.iter().find(|i| i.id == *s).unwrap())
        .collect();
    assert!(sim_items.iter().all(|i| i.kind == ItemKind::MusicAlbum));
    assert!(sim_items.iter().all(|i| i.genres == ["Folk"]), "{sim:?}");
}

#[test]
fn imported_history_counts() {
    // Old servers' history: play counts and favourites only, no events.
    let items = movie_library();
    let me = id("me");
    let m = Model::build(
        Snapshot {
            items: items.clone(),
            user_data: vec![UserDataInput {
                user_id: me,
                item_id: id("Love Actually"),
                played: true,
                play_count: 4,
                last_played_at: Some(now() - Duration::days(400)),
                is_favorite: true,
                rating: None,
            }],
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let scope = Scope {
        user: Some(me),
        libraries: None,
    };
    let s = names(&m.suggestions(&[ItemKind::Movie], &scope, 2), &items);
    assert!(s.contains(&"About Time".to_owned()), "{s:?}");
    assert!(!s.contains(&"Love Actually".to_owned()));
}

#[test]
fn musicbrainz_ids_join_differently_spelled_artists() {
    let mbid = (
        "MusicBrainzArtist".to_owned(),
        "859d0860-d480-4efd-970c-c05d5f1776b8".to_owned(),
    );
    let items = vec![
        ItemInput {
            provider_ids: vec![mbid.clone()],
            ..ItemInput::new(id("artist"), ItemKind::MusicArtist, "Beyoncé")
        },
        ItemInput {
            artists: vec!["Beyonce".into()],
            provider_ids: vec![mbid],
            run_time_ticks: Some(4 * MIN),
            ..ItemInput::new(id("t1"), ItemKind::Audio, "Halo")
        },
    ];
    let m = Model::build(
        Snapshot {
            items,
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let mix = m.instant_mix(&MixSeed::Item(id("artist")), &Scope::default(), 5, 1);
    assert_eq!(mix, vec![id("t1")]);
}

#[test]
fn rows_are_never_built_around_a_movie_the_viewer_cannot_see() {
    let mut items = movie_library();
    items[0].library_id = Some(id("hidden")); // Arrival
    let me = id("me");
    let m = Model::build(
        Snapshot {
            items: items.clone(),
            events: vec![watched(me, "Arrival", 1), watched(me, "Notting Hill", 3)],
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let libs = [id("movies")];
    let scope = Scope {
        user: Some(me),
        libraries: Some(&libs),
    };
    let rows = m.movie_recommendations(&scope, 10, 4);
    assert!(!rows.is_empty());
    assert!(
        rows.iter()
            .all(|r| r.baseline_name != "Arrival" && r.baseline_name != "Denis Villeneuve")
    );
}

#[test]
fn suggestions_report_how_many_were_eligible() {
    let items = movie_library();
    let me = id("me");
    let m = Model::build(
        Snapshot {
            items,
            events: vec![watched(me, "Arrival", 1)],
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let scope = Scope {
        user: Some(me),
        libraries: None,
    };
    let (ids, total) = m.suggestions_counted(&[ItemKind::Movie], &scope, 3);
    assert_eq!(ids.len(), 3);
    assert_eq!(total, 9);
}

#[test]
fn playlist_mixes_follow_the_playlist_entries() {
    let lib = music_library();
    let mut items = lib.items.clone();
    items.push(ItemInput::new(
        id("my playlist"),
        ItemKind::Playlist,
        "Folk evening",
    ));
    let m = Model::build(
        Snapshot {
            items,
            playlists: vec![(
                id("my playlist"),
                vec![id("Nick Drake 0-1"), id("Joni Mitchell 1-2")],
            )],
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let mix = m.instant_mix(&MixSeed::Item(id("my playlist")), &Scope::default(), 20, 4);
    assert!(!mix.is_empty());
    let artists: Vec<String> = mix.iter().map(|&t| lib.artist_of(t)).collect();
    let folk = ["Nick Drake", "Joni Mitchell", "Vashti Bunyan"];
    assert!(
        artists.iter().all(|a| folk.contains(&a.as_str())),
        "{artists:?}"
    );
}

#[test]
fn tracks_find_their_album_through_album_id() {
    // Tracks in a disc folder: the parent is "CD1", the album is linked.
    let mut items = vec![
        ItemInput {
            album_artists: vec!["Nick Drake".into()],
            genres: vec!["Folk".into()],
            ..ItemInput::new(id("Pink Moon"), ItemKind::MusicAlbum, "Pink Moon")
        },
        ItemInput::new(id("cd1"), ItemKind::Folder, "CD1"),
    ];
    for t in 0..3 {
        items.push(ItemInput {
            parent_id: Some(id("cd1")),
            album_id: Some(id("Pink Moon")),
            artists: vec!["Nick Drake".into()],
            run_time_ticks: Some(4 * MIN),
            ..ItemInput::new(id(&format!("pm{t}")), ItemKind::Audio, format!("Song {t}"))
        });
    }
    let m = Model::build(
        Snapshot {
            items,
            ..Snapshot::default()
        },
        Params::default(),
        now(),
    );
    let mix = m.instant_mix(&MixSeed::Item(id("Pink Moon")), &Scope::default(), 10, 2);
    assert_eq!(mix.len(), 3);
}
