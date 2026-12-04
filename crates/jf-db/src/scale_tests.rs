//! A kenmore-sized database (about 200k items, 870k outside ids) and the
//! latency of the queries browsing and the recommender run on it.
//!
//! Run with `cargo test --release -p jf-db scale -- --ignored --nocapture`.
//! Set `JF_SCALE_DB` to a path to keep the generated database between runs.

use std::path::PathBuf;
use std::time::Instant;

use jf_core::id::JfId;
use jf_core::item::ItemKind;

use crate::{Db, ItemQuery, ItemSort, NameQuery, collections_folder_id};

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

struct Ids {
    movies: JfId,
    shows: JfId,
    music: JfId,
    users: Vec<JfId>,
}

const MEDIA_INFO_VIDEO: usize = 4000;
const MEDIA_INFO_AUDIO: usize = 1200;

#[allow(clippy::too_many_lines)]
async fn generate(db: &Db) -> Ids {
    let mut r = Lcg(7);
    let ts = "2024-01-01T00:00:00Z";
    let mut tx = db.pool.begin().await.unwrap();
    let mut n = 0u64;
    let lib = |name: &str| JfId::for_item("lib", name, false);
    let (movies, shows, music) = (lib("movies"), lib("shows"), lib("music"));
    for (id, name) in [(movies, "Movies"), (shows, "Shows"), (music, "Music")] {
        sqlx::query(
            "INSERT INTO items (id, kind, name, sort_name, is_folder, created_at, updated_at)
             VALUES (?, 'CollectionFolder', ?, ?, 1, ?, ?)",
        )
        .bind(id.to_n())
        .bind(name)
        .bind(name)
        .bind(ts)
        .bind(ts)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    let blob = |len: usize| format!("{{\"Streams\":\"{}\"}}", "x".repeat(len));
    let video_info = blob(MEDIA_INFO_VIDEO);
    let audio_info = blob(MEDIA_INFO_AUDIO);
    let genres = |r: &mut Lcg, pool: usize| -> Vec<String> {
        (0..1 + r.next(3))
            .map(|_| format!("Genre {}", r.next(pool)))
            .collect()
    };
    let people = |r: &mut Lcg, k: usize| -> serde_json::Value {
        (0..k)
            .map(|_| {
                serde_json::json!({"Name": format!("Person {}", r.next(40_000)),
                                   "Type": if r.next(10) == 0 { "Director" } else { "Actor" }})
            })
            .collect()
    };
    let mut all = Vec::new();
    macro_rules! item {
        ($kind:expr, $name:expr, $parent:expr, $lib:expr, $series:expr, $season:expr,
         $album:expr, $meta:expr, $info:expr) => {{
            let id = JfId::new_random();
            let name: String = $name;
            sqlx::query(
                "INSERT INTO items (id, kind, name, sort_name, parent_id, library_id, series_id,
                     season_id, album_id, is_folder, production_year, community_rating,
                     run_time_ticks, official_rating, premiere_date, metadata, media_info, path,
                     created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(id.to_n())
            .bind($kind.as_str())
            .bind(&name)
            .bind(name.to_lowercase())
            .bind($parent.map(|p: JfId| p.to_n()))
            .bind($lib.to_n())
            .bind($series.map(|p: JfId| p.to_n()))
            .bind($season.map(|p: JfId| p.to_n()))
            .bind($album.map(|p: JfId| p.to_n()))
            .bind(matches!(
                $kind,
                ItemKind::Series | ItemKind::Season | ItemKind::MusicAlbum | ItemKind::MusicArtist
            ))
            .bind(1950 + i64::try_from(r.next(75)).unwrap())
            .bind(5.0 + f64::from(u32::try_from(r.next(50)).unwrap()) / 10.0)
            .bind(i64::try_from(r.next(100) + 1).unwrap() * 600_000_000)
            .bind(["PG", "PG-13", "R", "TV-MA", "G"][r.next(5)])
            .bind(format!("{}-01-01", 1950 + r.next(75)))
            .bind($meta.to_string())
            .bind($info)
            .bind(format!("/media/{}", id.to_n()))
            .bind(ts)
            .bind(ts)
            .execute(&mut *tx)
            .await
            .unwrap();
            for p in ["Tmdb", "Imdb", "Tvdb", "MusicBrainzTrack"]
                .iter()
                .take(1 + r.next(4))
            {
                sqlx::query(
                    "INSERT INTO item_external_ids (item_id, provider, value) VALUES (?, ?, ?)",
                )
                .bind(id.to_n())
                .bind(*p)
                .bind(format!("{}", r.next(10_000_000)))
                .execute(&mut *tx)
                .await
                .unwrap();
            }
            n += 1;
            all.push(id);
            id
        }};
    }
    let none: Option<JfId> = None;
    // 3,000 movies.
    for m in 0..3000 {
        let meta = serde_json::json!({"Genres": genres(&mut r, 25), "People": people(&mut r, 15),
                                      "Studios": [format!("Studio {}", r.next(300))]});
        item!(
            ItemKind::Movie,
            format!("Movie {m}"),
            Some(movies),
            movies,
            none,
            none,
            none,
            meta,
            Some(&video_info)
        );
    }
    // 600 series, 3,000 seasons, ~40,000 episodes.
    for s in 0..600 {
        let meta = serde_json::json!({"Genres": genres(&mut r, 25), "People": people(&mut r, 10)});
        let series = item!(
            ItemKind::Series,
            format!("Show {s}"),
            Some(shows),
            shows,
            none,
            none,
            none,
            meta,
            None::<&String>
        );
        for se in 0..5 {
            let season = item!(
                ItemKind::Season,
                format!("Season {se}"),
                Some(series),
                shows,
                Some(series),
                none,
                none,
                serde_json::json!({}),
                None::<&String>
            );
            for e in 0..(5 + r.next(18)) {
                let meta = serde_json::json!({"People": people(&mut r, 3)});
                item!(
                    ItemKind::Episode,
                    format!("Episode {e}"),
                    Some(season),
                    shows,
                    Some(series),
                    Some(season),
                    none,
                    meta,
                    Some(&video_info)
                );
            }
        }
    }
    // 5,600 artists, ~20,000 albums, ~130,000 tracks.
    for a in 0..5600 {
        let artist = format!("Artist {a}");
        item!(
            ItemKind::MusicArtist,
            artist.clone(),
            Some(music),
            music,
            none,
            none,
            none,
            serde_json::json!({}),
            None::<&String>
        );
        for al in 0..(1 + r.next(6)) {
            let g = genres(&mut r, 600);
            let meta = serde_json::json!({"Genres": g, "AlbumArtists": [artist.clone()]});
            let album = item!(
                ItemKind::MusicAlbum,
                format!("{artist} {al}"),
                Some(music),
                music,
                none,
                none,
                none,
                meta,
                None::<&String>
            );
            for t in 0..(3 + r.next(7)) {
                let meta = serde_json::json!({"Genres": g, "Artists": [artist.clone()],
                                              "AlbumArtists": [artist.clone()]});
                item!(
                    ItemKind::Audio,
                    format!("{artist} {al}-{t}"),
                    Some(album),
                    music,
                    none,
                    none,
                    Some(album),
                    meta,
                    Some(&audio_info)
                );
            }
        }
    }
    // Three users with a history.
    let mut users = Vec::new();
    for u in 0..3 {
        let id = JfId::new_random();
        sqlx::query("INSERT INTO users (id, name, created_at) VALUES (?, ?, ?)")
            .bind(id.to_n())
            .bind(format!("user{u}"))
            .bind(ts)
            .execute(&mut *tx)
            .await
            .unwrap();
        for _ in 0..8000 {
            let item = all[r.next(all.len())];
            sqlx::query(
                "INSERT INTO user_item_data (user_id, item_id, played, play_count, last_played_at,
                     playback_position_ticks, is_favorite)
                 VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
            )
            .bind(id.to_n())
            .bind(item.to_n())
            .bind(r.next(5) != 0)
            .bind(1)
            .bind(format!("2025-0{}-01T00:00:00Z", 1 + r.next(9)))
            .bind(if r.next(40) == 0 { 6_000_000_000i64 } else { 0 })
            .bind(r.next(30) == 0)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        users.push(id);
    }
    tx.commit().await.unwrap();
    sqlx::query("UPDATE items SET is_virtual = 0")
        .execute(&db.pool)
        .await
        .unwrap();
    db.sync_names().await.unwrap();
    eprintln!("generated {n} items");
    let _ = collections_folder_id();
    Ids {
        movies,
        shows,
        music,
        users,
    }
}

async fn open() -> (Db, Ids) {
    let path = std::env::var("JF_SCALE_DB").map_or_else(
        |_| std::env::temp_dir().join(format!("jf-scale-{}.db", std::process::id())),
        PathBuf::from,
    );
    let fresh = !path.exists();
    let db = Db::open(&path).await.unwrap();
    if fresh {
        let ids = generate(&db).await;
        return (db, ids);
    }
    let lib = |name: &str| JfId::for_item("lib", name, false);
    let users: Vec<(String,)> = sqlx::query_as("SELECT id FROM users ORDER BY name")
        .fetch_all(&db.pool)
        .await
        .unwrap();
    let ids = Ids {
        movies: lib("movies"),
        shows: lib("shows"),
        music: lib("music"),
        users: users.into_iter().map(|(u,)| u.parse().unwrap()).collect(),
    };
    (db, ids)
}

macro_rules! timed {
    ($label:expr, $e:expr) => {{
        // Once to warm the cache, as a server that has been up a while.
        let _ = $e;
        let t = Instant::now();
        let v = $e;
        eprintln!("{:>7.1} ms  {}", t.elapsed().as_secs_f64() * 1000.0, $label);
        v
    }};
}

#[tokio::test]
#[ignore = "slow; a benchmark"]
#[allow(clippy::too_many_lines)]
async fn scale() {
    let (db, ids) = open().await;
    let u = ids.users[0];
    let q = |f: &dyn Fn(&mut ItemQuery)| {
        let mut q = ItemQuery {
            user_id: Some(u),
            exclude_virtual: true,
            limit: Some(50),
            ..ItemQuery::default()
        };
        f(&mut q);
        q
    };
    let resume = q(&|q| {
        q.include_kinds = vec![ItemKind::Movie, ItemKind::Episode];
        q.recursive = true;
        q.is_resumable = true;
        q.sort = vec![(ItemSort::DatePlayed, true)];
    });
    timed!("resume", db.query_items(&resume).await.unwrap());
    let unplayed_eps = q(&|q| {
        q.library_ids = Some(vec![ids.shows]);
        q.parent_id = Some(ids.shows);
        q.recursive = true;
        q.include_kinds = vec![ItemKind::Episode];
        q.is_played = Some(false);
    });
    timed!(
        "unplayed episodes in a library",
        db.query_items(&unplayed_eps).await.unwrap()
    );
    let movies = q(&|q| {
        q.parent_id = Some(ids.movies);
        q.recursive = true;
        q.include_kinds = vec![ItemKind::Movie];
        q.sort = vec![(ItemSort::SortName, false)];
    });
    timed!("movies by name", db.query_items(&movies).await.unwrap());
    let latest = q(&|q| {
        q.parent_id = Some(ids.movies);
        q.recursive = true;
        q.include_kinds = vec![ItemKind::Movie];
        q.is_played = Some(false);
        q.sort = vec![(ItemSort::DateCreated, true)];
        q.limit = Some(16);
    });
    timed!(
        "latest unplayed movies",
        db.query_items(&latest).await.unwrap()
    );
    let albums = q(&|q| {
        q.parent_id = Some(ids.music);
        q.recursive = true;
        q.include_kinds = vec![ItemKind::MusicAlbum];
        q.sort = vec![(ItemSort::SortName, false)];
    });
    timed!("albums by name", db.query_items(&albums).await.unwrap());
    let favs = q(&|q| {
        q.recursive = true;
        q.include_kinds = vec![ItemKind::Audio];
        q.is_favorite = Some(true);
    });
    timed!("favourite songs", db.query_items(&favs).await.unwrap());
    let collapse = q(&|q| {
        q.parent_id = Some(ids.movies);
        q.recursive = true;
        q.include_kinds = vec![ItemKind::Movie, ItemKind::BoxSet];
        q.collapse_box_sets = true;
    });
    timed!(
        "movies with collections collapsed",
        db.query_items(&collapse).await.unwrap()
    );
    let songs = q(&|q| {
        q.parent_id = Some(ids.music);
        q.recursive = true;
        q.include_kinds = vec![ItemKind::Audio];
        q.sort = vec![(ItemSort::SortName, false)];
        q.start_index = 60_000;
    });
    timed!("songs page 1200", db.query_items(&songs).await.unwrap());
    let genres = |kinds: Vec<ItemKind>, lib: JfId| NameQuery {
        item_kinds: kinds,
        library_ids: Some(vec![lib]),
        limit: Some(100),
        ..NameQuery::default()
    };
    timed!(
        "movie genres",
        db.names(ItemKind::Genre, &genres(vec![ItemKind::Movie], ids.movies))
            .await
            .unwrap()
    );
    timed!(
        "music genres",
        db.names(
            ItemKind::Genre,
            &genres(vec![ItemKind::MusicAlbum], ids.music)
        )
        .await
        .unwrap()
    );
    timed!(
        "all genres",
        db.names(
            ItemKind::Genre,
            &NameQuery {
                limit: Some(100),
                ..NameQuery::default()
            }
        )
        .await
        .unwrap()
    );
    timed!(
        "people",
        db.names(
            ItemKind::Person,
            &NameQuery {
                limit: Some(100),
                ..NameQuery::default()
            }
        )
        .await
        .unwrap()
    );
    timed!(
        "scan: stored fingerprints",
        db.stored_fingerprints(ids.music).await.unwrap().len()
    );
    timed!(
        "scan: refresh targets",
        db.refresh_targets(ids.music).await.unwrap().len()
    );
    timed!("scan: sync names", db.sync_names().await.unwrap());
    timed!("rec fingerprint", db.rec_fingerprint().await.unwrap());
    timed!("rec items", db.rec_items().await.unwrap().len());
    timed!(
        "rec external ids",
        db.rec_external_ids().await.unwrap().len()
    );
}
