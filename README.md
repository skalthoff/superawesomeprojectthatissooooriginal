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
| `jf-transcode` | Playback decisions from the client's device profile, the quality ladder, the fixed segment grid, ffmpeg on the Arc A380 (QSV/VA-API, with CPU fallback), seek-started encodes and the segment cache |
| `jf-subtitles` | Subtitle parsing and conversion (SRT, WebVTT, ASS/SSA, TTML, JSON), one-pass extraction of embedded tracks and fonts, the delivery choice per client |
| `jf-segments` | Intro, credits, recap and preview detection (chapter names, audio fingerprints shared across a season) for the media segments API |
| `jf-db` | SQLite schema and queries (sqlx): users, libraries, the item tree, the play-event log |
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

## Recommendations-ready data

Upstream Jellyfin stores only a play count and last-played date. jellyfin-rs
also records an append-only `play_events` log (start, progress, skip, finish,
favourite, rating, with device and time), stable external ids (MusicBrainz,
TMDB, IMDb) per item, and an `item_features` table for computed audio and
metadata features, so a recommendation engine can be added without schema
changes.

## Development

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

GPL-2.0-only, as upstream Jellyfin. Localisation data in
`crates/jf-core/src/localization/` is taken from Jellyfin.
