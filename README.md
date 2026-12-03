# jellyfin-rs

A ground-up rewrite of the [Jellyfin](https://jellyfin.org) media server in Rust.

It speaks the same HTTP API as Jellyfin, so existing clients (Jellyfin Web,
Android, Swiftfin, Finamp, Symfonium, Infuse, Kodi) work unchanged. One server
covers movies, TV and music. It is tuned for a single home server: a Ryzen 7
3700X with an Intel Arc A380 for transcoding, ZFS for media and NVMe for the
database and caches.

## Status

Phase 0 (foundation): the first-run setup wizard, login and the official web
client work. No libraries or playback yet.

| Phase | Scope |
| --- | --- |
| 0 | Workspace, config, database, auth, setup wizard, web client |
| 1 | Movies and TV: scanning, metadata, browsing, direct play |
| 2 | Video transcoding on the Arc A380 (QSV/VAAPI), subtitles, trickplay |
| 3 | Music: tag scanning, artists/albums, audio streaming, playlists |
| 4 | Recommendations, search, sessions and remote control, admin |
| 5 | SyncPlay, Live TV, plugins (WebAssembly), new features |

## Layout

| Crate | Job |
| --- | --- |
| `jf-core` | Config, Jellyfin-format ids, localisation tables |
| `jf-naming` | File and folder name parsing, ported from Jellyfin with its test cases |
| `jf-library` | Library scanning: folders into movies, series, seasons, episodes and extras, with Jellyfin's item ids; NFO files and local images |
| `jf-media` | ffprobe now, ffmpeg transcoding later |
| `jf-subtitles` | Subtitle parsing and conversion (SRT, WebVTT, ASS/SSA, TTML, JSON), one-pass extraction of embedded tracks and fonts, the delivery choice per client |
| `jf-db` | SQLite schema and queries (sqlx): users, libraries, the item tree, the play-event log |
| `jf-recommend` | Recommendations: taste from plays and skips, co-listening, metadata similarity; similar items, suggestions, movie rows, instant mixes |
| `jf-service` | Background work: scan, read local metadata, probe; periodic rescans |
| `jf-api` | axum routes matching Jellyfin's paths and JSON |
| `jf-server` | The `jellyfin-rs` binary |

Dependencies only point down that list: the API calls the database, never
the other way round. All `unsafe` code is forbidden workspace-wide.

## Running

```sh
cargo run --release -- --config deploy/config.toml
```

Config keys (all optional): `bind` (default `0.0.0.0:8096`), `data_dir`,
`cache_dir`, `web_dir` (a jellyfin-web build to serve at `/web`), `base_url`,
`known_proxies` (reverse proxies trusted to report the client address),
`ffmpeg` and `ffprobe` (binaries; default from `PATH`), `probe_concurrency`
(files probed at once during a scan, default 4) and `scan_interval_minutes`
(automatic rescans of every library, default 720; 0 turns them off).

With Docker, the image bundles the official web client:

```sh
docker build -t jellyfin-rs .
docker compose -f deploy/compose.kenmore.yml up -d   # serves on :8097
```

## Recommendations

`jf-recommend` answers `/Items/{id}/Similar` (and the Movies, Shows,
Albums, Artists and Trailers variants), `/Items/Suggestions`,
`/Movies/Recommendations` and every `InstantMix` route, so existing clients
pick it up without changes. It runs locally and in memory, rebuilt in the
background (checked every 5 minutes, only when plays or the library
changed). On a library the size of kenmore's (157k tracks, 9k episodes, 220k
play events) a build takes under a second and a 200-track mix about a
millisecond.

It blends three kinds of evidence:

- **Taste** from the `play_events` log and imported play counts: finished
  plays count for an item, skips and quick abandons against it, favourites
  and ratings on top, older plays counting for less. Episodes roll up into
  series, tracks into albums and artists.
- **Collaborative** links: titles liked by the same people, and tracks,
  albums and artists played near each other in a listening session.
- **Content**: TF-IDF over genres, people, studios, tags, collections,
  artists and decade; artists line up by MusicBrainz id; computed
  embeddings in `item_features` (feature `embedding`) are blended in when
  present.

Instant mixes start from the seed, draw on the seed's artists and the
artists heard alongside them, leave out songs the listener skips and ones
played in the last few hours, and space artists so no one artist or album
takes over.

Upstream Jellyfin stores only a play count and last-played date. jellyfin-rs
also records the append-only `play_events` log (start, progress, skip,
finish, favourite, rating, with device and time) and stable external ids
(MusicBrainz, TMDB, IMDb) per item.

## Development

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

GPL-2.0-only, as upstream Jellyfin. Localisation data in
`crates/jf-core/src/localization/` is taken from Jellyfin.
