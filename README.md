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
| `jf-providers` | Internet metadata: TMDB, MusicBrainz, Cover Art Archive, Discogs; rate-limited HTTP; artwork downloads |
| `jf-transcode` | Playback decisions from the client's device profile, the quality ladder, the fixed segment grid, ffmpeg on the Arc A380 (QSV/VA-API, with CPU fallback), seek-started encodes and the segment cache |
| `jf-subtitles` | Subtitle parsing and conversion (SRT, WebVTT, ASS/SSA, TTML, JSON), one-pass extraction of embedded tracks and fonts, the delivery choice per client |
| `jf-trickplay` | Seek-bar thumbnails: tile sets made with ffmpeg on the GPU in the background, or reused from an old Jellyfin; the HLS image playlist |
| `jf-segments` | Intro, credits, recap and preview detection (chapter names, audio fingerprints shared across a season) for the media segments API |
| `jf-music` | Audio tags (lofty), artist and genre ids, album roll-ups, lyrics files, embedded cover art |
| `jf-db` | SQLite schema and queries (sqlx): users, libraries, the item tree, the play-event log |
| `jf-recommend` | Recommendations: taste from plays and skips, co-listening, metadata similarity; similar items, suggestions, movie rows, instant mixes |
| `jf-service` | Background work: scan, read local metadata, probe; periodic rescans |
| `jf-api` | axum routes matching Jellyfin's paths and JSON |
| `jf-server` | The `jellyfin-rs` binary |
| `jf-compat` | Client compatibility tests (not part of the server; see below) |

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
(files probed at once during a scan, default 4), `music_scan_concurrency`
(audio files whose tags are read at once, default 8), `lrclib_url` (where
lyrics for tracks without a lyrics file are looked up, default
`https://lrclib.net`; empty turns it off) and `scan_interval_minutes`
(automatic rescans of every library, default 720; 0 turns them off).

`[lrclib_dump]` keeps a local copy of the whole LRCLIB database so lyrics
are matched offline, the way LRCLIB matches them (title, artist, album,
duration within 2 s); only songs it lacks go to `lrclib_url`. Keys: `dir`
(where it is downloaded and kept; unset turns it off; the download is about
64 GB gzipped and unpacks larger, so use a big disk), `auto_download`
(default true: the "Refresh LRCLIB lyrics database" task, at startup and
weekly, fetches a newer dump when LRCLIB publishes one, resuming interrupted
downloads), `list_url` and `download_url` (where dumps are listed and
downloaded from, as lrclib.net/db-dumps does).

### Internet metadata

New movies and series get metadata and artwork from TMDB; albums and
artists from MusicBrainz, the Cover Art Archive and (optionally) Discogs.
Items carried over from Jellyfin keep their metadata, NFO files and images
next to the media always win, and fields locked in Jellyfin or by an NFO
`<lockdata>` are never touched. Automatic lookups only fill empty fields.

```toml
[metadata]
enabled = true            # false: no internet lookups at all
tmdb_api_key = "..."      # your own key from themoviedb.org (v3 key or v4 token)
tmdb_read_token = "..."   # or the v4 API read access token; wins over tmdb_api_key
discogs_token = "..."     # optional, for artist photos and biographies
musicbrainz = true        # MusicBrainz + Cover Art Archive for music
max_backdrops = 3
# image_dir = "/data/metadata/images"   # default: <data_dir>/metadata/images
```

Keys can come from the environment instead of the file
(`JELLYFIN_RS_TMDB_API_KEY`, `JELLYFIN_RS_TMDB_READ_TOKEN`,
`JELLYFIN_RS_DISCOGS_TOKEN`), so they never
need to be in a checked-in file or the image. Requests stay under each
service's rate limit (MusicBrainz: one a second); downloaded artwork is
kept in `image_dir`, not the cache, because fetching thousands of covers
again would take hours.

Subtitle search and download (the apps' "Search for subtitles" button) use
OpenSubtitles.com, replacing the Open Subtitles plugin:

```toml
[opensubtitles]
api_key = "..."    # from an OpenSubtitles.com API consumer; without it search is off
username = "..."   # optional: your account, for more than a few downloads a day
password = "..."
```

Or `JELLYFIN_RS_OPENSUBTITLES_API_KEY`, `..._USERNAME` and `..._PASSWORD`.
Downloads are saved beside the video as `Video.eng.srt`.

### Trickplay (seek-bar previews)

Thumbnails above the seek bar, in Jellyfin's tile layout and API, so Jellyfin
Web and the apps show them. A background job makes them for new videos after
each scan, newest first, one at a time at idle CPU and disk priority, with
VA-API decoding on the GPU (the CPU if that fails). Tiles left by an old
Jellyfin are reused instead of made again: the importer copies them from its
`data/trickplay`, and a `movie.trickplay/` folder beside a video is picked up.
The dashboard's "Generate Trickplay Images" task runs or stops the job, and
`transcode-selftest` makes thumbnails from an SDR and an HDR clip.

```toml
[trickplay]
enabled = true          # false: only on request (the dashboard task)
widths = [320]
interval_ms = 10000
tile_width = 10         # thumbnails per tile, across and down
tile_height = 10
hw_decode = true
keyframes_only = true   # much faster; a thumbnail can be a few seconds off
# import_dirs = ["/old/jellyfin/data/trickplay"]   # reuse tiles found here
```

### Backups

The dashboard's Backups page makes, lists and restores backups: a zip with a
snapshot of the database (taken while the server runs) and, if ticked, the
metadata images and trickplay tiles. A restore stops the server; the
container restarts it and the backup's database replaces the current one
before it opens (the old file is kept as `jellyfin-rs.db.before-restore`).
A database-only backup is also made every night.

```toml
[backup]
# dir = "/backups"   # default: <data_dir>/backups
nightly = true
hour = 4             # local time
keep = 7             # nightly backups kept; ones made by hand are never deleted
```

`jellyfin-rs healthcheck` asks a running server's `/health` endpoint whether
it is up (exit 0 or 1); the Docker image uses it as its HEALTHCHECK.

### Docker

CI builds the image on every PR and publishes it from `main` as
`ghcr.io/skalthoff/jellyfin-rs:edge` (plus `sha-<commit>`, and version tags
from `v*` git tags). It bundles the official web client, jellyfin-ffmpeg
(with Intel's iHD VAAPI driver and libvpl for QSV) and Intel's OpenCL
runtime for HDR tone mapping on Arc GPUs, and runs as an unprivileged user.

```sh
docker build -t jellyfin-rs .
deploy/smoke-test.sh jellyfin-rs      # what CI checks, no GPU needed
```

The kenmore deployment (compose file, config, and the trial, changeover and
rollback runbook) is in [`deploy/kenmore/`](deploy/kenmore/RUNBOOK.md).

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

## Client compatibility tests

`crates/jf-compat` replays, request by request, what the apps used on
kenmore send: Jellyfin Web (also the shell of the iOS, Android and webOS
apps), Android TV, Jellyfin Media Player, Jellify, Lyrebird Desktop and Seerr. Each file in
`crates/jf-compat/scenarios/` is one task in one app (log in and load home,
play a movie, browse an album…). Every JSON response is also checked against
Jellyfin 12.4's OpenAPI schema with the decoding rules of the official Kotlin
SDK, which Android TV and the Android app use: a missing non-null field or a
wrong type there crashes the app, so it fails the test.

- `cargo test -p jf-compat` runs the scenarios against jellyfin-rs on a
  generated fixture library (ffmpeg needed). Steps that do not work yet are
  listed in `crates/jf-compat/known-gaps.toml`; anything else failing is a
  regression. After implementing an endpoint, refresh the list with
  `JF_COMPAT_BLESS=1 cargo test -p jf-compat --test clients`. The report is
  written to `target/tmp/compat-report.md`.
- CI also runs every scenario against real Jellyfin 12.4 (Docker), where all
  steps must pass. That keeps the scenarios honest.
- To check any server by hand:
  `cargo run -p jf-compat -- --url http://host:8096 --media /tmp/jf-media --server-media /media`
  (a fresh server: the first scenario runs the setup wizard).

## License

GPL-2.0-only, as upstream Jellyfin. Localisation data in
`crates/jf-core/src/localization/` is taken from Jellyfin.
