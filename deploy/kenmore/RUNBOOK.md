# kenmore: trial, changeover and rollback

> **Status: changed over on 5 December 2026** (08:49 to 09:05 UTC, about
> 16 minutes down, image `sha-5ca93e9`). jellyfin-rs now answers on both old
> ports, 8096 and 8097, the second one via `compose.override.yml` in the
> stack dir, so no NPM rule was changed. The old `jellyfin` and
> `jellyfin-music` containers are stopped with restart set to `no`; keep
> them until about 19 December, then see *Decommission*. Snapshot:
> `bulk@pre-jellyfin-rs-20261205-0818`. Config backup:
> `/mnt/speedy/backups/jellyfin-pre-rs-<STAMP>.tgz`. The agent's report is
> `CHANGEOVER-REPORT-2026-12-05.md` in the stack dir.
>
> Rollback after this point loses everything done on jellyfin-rs since
> the changeover. To roll back: stop the new server, remove the override,
> set the old containers' restart policy back and start them (see
> *Rollback*).

This replaces the two Jellyfin containers on kenmore, `jellyfin`
(`jellyfin/jellyfin:12`, movies and TV) and `jellyfin-music`
(`ghcr.io/skalthoff/porcupine`, music), with one `jellyfin-rs` container that
carries over every user, login, play state, favourite and Playback Reporting
row from both.

The old containers and their config dirs are never written to. The importer
mounts them read-only, and the new server keeps its own database under
`/mnt/jellyfin-ssd/jellyfin-rs`. Rollback is therefore "stop the new one,
start the old ones". The snapshots in step C3 are a second safety net.

Files in this directory:

| File | Goes to |
| --- | --- |
| `compose.yml` | The stack dir, `/mnt/speedy/stacks/jellyfin-rs/compose.yml` |
| `.env.example` | Same dir, as `.env` |
| `config.toml` | `/mnt/jellyfin-ssd/jellyfin-rs/config.toml` |

All commands run on kenmore. `$STACK` is the stack dir
(`/mnt/speedy/stacks/jellyfin-rs`).

**kenmore facts** (checked 2026-12-03; the defaults in `.env.example`,
`compose.yml` and `config.toml` already use them):

| | Old `jellyfin` (video) | Old `jellyfin-music` |
| --- | --- | --- |
| Config dir | `/mnt/jellyfin-ssd/config` | `/mnt/jellyfin-ssd/porcupine/config` |
| Media in container | `/media3` = plex/movies, `/media4` = plex/tv | `/momusic` = Music, `/sMusic` = plex/music, `/35BMusic` |
| Network, port | host network, 8096 | bridge, host 8097 |
| NPM proxy host | #5 jellyfin / home.jellyfin / plex.skalthoff.com → kenmore.skalthoff.com:8096 | #41 music.skalthoff.com → kenmore.skalthoff.com:8097 |

Both run as 1000:1000 in UTC; render gid is 993. NPM (`npm-app-1`) runs on
the host network; `kenmore.skalthoff.com` is kenmore's tailscale address.

---

## Preparation (once, any time before the trial)

**P1. Find what the old containers mount.** Item ids are a hash of the file
path *inside the container*, so the new server must see media at the same
paths the old ones did.

```sh
docker inspect jellyfin jellyfin-music \
  -f '{{.Name}} user={{.Config.User}}{{range .Mounts}}
  {{.Source}} -> {{.Destination}} ro={{not .RW}}{{end}}'
```

- Media: `compose.yml` mounts each library at the path the old containers
  used (`/media3`, `/media4`, `/momusic`, `/sMusic`, `/35BMusic`; see the table
  above), so item ids and library paths match without remapping. If a
  mount ever changes on the old side, change both services in
  `compose.yml` to match before importing.
- Time zone: Playback Reporting stores the old servers' local time. The
  importer reads `TZ` from `.env`; set it to the zone the old containers ran
  in (`docker exec jellyfin date` shows it), or pass `--timezone`.
- Config: note the host dir mounted at `/config` for each. Those go in `.env`
  as `OLD_VIDEO_CONFIG` and `OLD_MUSIC_CONFIG`.
- User: note `user=`. Empty means the old servers ran as root.

**P2. Create the new dirs and pick the user.**

```sh
sudo mkdir -p /mnt/jellyfin-ssd/jellyfin-rs/{data,cache}
sudo chown -R 1000:1000 /mnt/jellyfin-ssd/jellyfin-rs      # or your JF_UID:JF_GID
getent group render | cut -d: -f3                         # -> RENDER_GID
```

Check that uid 1000 can read every media folder (no output means fine):

```sh
docker run --rm --user 1000:1000 -v /mnt/speedy:/mnt/speedy:ro \
  --entrypoint find ghcr.io/skalthoff/jellyfin-rs:edge \
  /mnt/speedy/plex /mnt/speedy/Music /mnt/speedy/35BMusic \
  -maxdepth 3 ! -readable -print -quit
```

If it prints a path, either set `JF_UID`/`JF_GID` in `.env` to the owner of
the media (`stat -c '%u:%g' /mnt/speedy/plex/movies`) and chown the new dirs
to match, or, as a last resort, `JF_UID=0 JF_GID=0` (what the old containers
most likely did).

**P3. Put the files in place.**

```sh
mkdir -p $STACK && cd $STACK
# copy compose.yml and .env.example here, then:
cp .env.example .env && $EDITOR .env          # RENDER_GID, TZ, OLD_*_CONFIG, JF_UID/GID
sudo cp config.toml /mnt/jellyfin-ssd/jellyfin-rs/config.toml
docker compose pull
```

**P4. Trust nginx-proxy-manager.** NPM runs on the host network and
forwards to `kenmore.skalthoff.com:<port>`, so requests reach the container
from this stack's network gateway (`10.200.1.1`, pinned in `compose.yml`),
or from kenmore's tailscale address `100.121.208.91` if Docker's userland
proxy is off. `config.toml` trusts both. T3 checks which one is right.

If `docker compose` complains that the network `jellyfin-rs_default` has a
different config (it was first created without the pinned subnet), remove
it once with `docker network rm jellyfin-rs_default`; nothing else uses it.

**P5. GPU check.** On the host, `ls -l /dev/dri/renderD128` should show group
`render`. Then, in one-off containers (the server isn't started):

```sh
docker compose run --rm --entrypoint /usr/lib/jellyfin-ffmpeg/vainfo jellyfin-rs \
  --display drm --device /dev/dri/renderD128
docker compose run --rm jellyfin-rs transcode-selftest
```

`vainfo` should list `iHD` and HEVC/AV1 encode entrypoints. The selftest
tries QSV, VAAPI and CPU pipelines and checks keyframe alignment.

**P6. Metadata keys.** New items get metadata from TMDB with your own
credentials (not Jellyfin's built-in ones). Keep them on kenmore only, never
in the repo. They go in `$STACK/.env`:

```sh
TMDB_KEY=<your TMDB v3 API key>
TMDB_RAT=<your TMDB v4 API read access token>
```

One of the two is enough; the read token is used when both are set.
Compose passes them to the server as `JELLYFIN_RS_TMDB_API_KEY` and
`JELLYFIN_RS_TMDB_READ_TOKEN`. Keep `.env` private (`chmod 600 .env`).
Other optional secrets go in `secrets.env`, which compose loads if it exists:

```sh
cd $STACK
install -m 600 /dev/null secrets.env
echo '# JELLYFIN_RS_DISCOGS_TOKEN=<optional Discogs personal token>' >> secrets.env
```

Don't also set `JELLYFIN_RS_TMDB_API_KEY` in `secrets.env`: the compose
mapping from `.env` overrides it. Imported items
are never looked up again, so the key only matters for media added after
the changeover (and a full library refresh).

---

## Trial (side by side, nothing changes for anyone)

The old servers keep running on their ports (8096 and 8097); jellyfin-rs
runs on **8098** (`JF_PORT=8098` in `.env`). Nothing in NPM changes.

**T0. Prescan the libraries.** Scanning ~183,000 music tracks takes about
30 minutes, so do it ahead of time while the old servers run. It creates and
scans the libraries only (no users, no history) into
`/data/import-prescan.db`; every later import starts from it and only scans
what changed:

```sh
cd $STACK
docker compose run --rm importer import \
  --video /old/jellyfin --music /old/jellyfin-music --prescan
```

**T1. Dry-run import against live copies.** A dry run also works beside an
existing jellyfin-rs database (a trial), which it never touches. The importer copies the DB files
(and any `-wal`) to a temp dir before reading, so it is safe while the old
servers run. A dry run writes nothing (and keeps the prescan):

```sh
docker compose run --rm importer import \
  --video /old/jellyfin --music /old/jellyfin-music --dry-run
```

With the prescan it should take a few minutes, not 33. Expect about 17 + 3
users (some merge), and on the video server about 40,000 watch-state rows
merged into ~13,300 (~12,700 played, ~120 favourites): Jellyfin keeps about
three rows per user and item, one per data key. The collections and
playlists lines show entries imported out of entries read; "entries naming
no item" should be 0. Signed-in devices unused for more than 90 days (old
Lyrebird test clients) are left behind; `--keep-sessions-days 0` keeps them
all. "stream info carried over" should cover nearly every movie, episode and
track; only files changed since the old server probed them get probed again. Anything else reported as unmatched is worth a look
before the real day.

**T2. Real trial import and start.**

```sh
docker compose run --rm importer        # refuses if /data already has users
docker compose up -d jellyfin-rs
docker compose ps                       # STATUS should become "(healthy)"
```

The import uses the prescan and then deletes it (its libraries are now in
the real database). The server's first scan skips probing for imported items.
Watch it with `docker compose logs -f jellyfin-rs`. The same log also goes
to daily files in `/data/log` (Dashboard > Logs), and the old servers'
activity log is carried over (Dashboard > Activity).

**T3. Try it.** Open `http://kenmore:8098` and sign in with an existing
account and password. Then check:

- [ ] Home screen shows the same Continue Watching / Next Up as the old server.
- [ ] Favourites and played ticks are there, for at least two users.
- [ ] A movie and an episode direct-play in Jellyfin Web.
- [ ] A forced transcode (set quality to 4 Mbps) starts fast, and seeking
      starts quickly. `sudo intel_gpu_top` on the host (package `intel-gpu-tools`)
      shows the Video engine busy.
- [ ] An HDR title tone-maps (OpenCL) without green or washed-out frames.
- [ ] Music: browse artists/albums, play an album, lyrics show; Jellify on a
      phone pointed at `http://kenmore:8098`.
- [ ] Android TV, iOS and the LG webOS app can add the server at :8098 and play.
- [ ] Seerr: in Seerr settings, a *test* connection to `http://kenmore:8098`
      with an API key from the new dashboard succeeds (don't save it yet).
- [ ] **Proxy trust.** Add a temporary NPM proxy host (e.g.
      `rs-test.skalthoff.com` → `http://kenmore.skalthoff.com:8098`, websockets
      on), sign in through it from a phone on mobile data, and check
      Dashboard → Activity / Devices: the phone's real IP must show, not
      `10.200.1.1` or `100.121.208.91`. If one of those shows, tell Claude
      which one, with `docker compose logs jellyfin-rs | grep -i forwarded`.
      Delete the temporary proxy host afterwards.

To repeat the trial with fresh data:
`docker compose down && sudo rm -rf /mnt/jellyfin-ssd/jellyfin-rs/data/*`,
then T0 and T2 again.

---

## Changeover (about 10 minutes, everyone offline)

**C0. Prescan (while the old servers still run, the hour before).** The trial
import used up the earlier prescan, so make a new one beside the trial data:

```sh
cd $STACK
docker compose run --rm importer import \
  --video /old/jellyfin --music /old/jellyfin-music --prescan
```

About 30 minutes the first time; run it again just before C2 to catch up on
anything added since (a minute or two).

**C1. Check the proxy hosts are as expected.** In NPM: #5
(jellyfin / home.jellyfin / plex.skalthoff.com) → `kenmore.skalthoff.com:8096`
and #41 (music.skalthoff.com) → `kenmore.skalthoff.com:8097`. If either
changed since 2026-12-03, note the new values for rollback.

**C2. Stop everything.**

```sh
cd $STACK && docker compose down                  # the trial server, if running
docker stop jellyfin jellyfin-music
docker update --restart=no jellyfin jellyfin-music   # keep them, but don't auto-start
```

(If the old containers are managed in Dockge, stop the stacks there instead,
and leave them stopped. Don't delete them.)

**C3. Snapshot.**

```sh
cd $STACK && set -a && . ./.env && set +a     # OLD_VIDEO_CONFIG, OLD_MUSIC_CONFIG
STAMP=$(date +%Y%m%d-%H%M); echo "STAMP=$STAMP"   # write it down
sudo mkdir -p /mnt/speedy/backups
sudo zfs snapshot -r bulk@pre-jellyfin-rs-$STAMP

# The old config/DB dirs are on the NVMe LV, not ZFS, so copy them too.
# Skip the caches (images and transcodes regenerate).
sudo tar --exclude='*/cache/*' --exclude='*/transcodes/*' \
  -C / -czf /mnt/speedy/backups/jellyfin-pre-rs-$STAMP.tgz \
  "${OLD_VIDEO_CONFIG#/}" "${OLD_MUSIC_CONFIG#/}"
```

**C4. Fresh import.**

```sh
# Drop the trial data but keep the prescan from C0, the trickplay tiles
# (item ids are stable, so the import reuses them instead of copying tens of
# GB again) and the logs.
sudo find /mnt/jellyfin-ssd/jellyfin-rs/data -mindepth 1 -maxdepth 1 \
  ! -name import-prescan.db ! -name trickplay ! -name log -exec rm -rf {} +
docker compose run --rm importer
```

It should print `starting from the prescanned libraries` near the top and take
a few minutes. Without a prescan it still works, it just scans everything
(about 30 minutes).

It must end with a summary and exit 0. If it fails, go to **Rollback**; nothing
has changed yet.

**C5. Take over the port.** Set `JF_PORT=8096` in `.env` (the old `jellyfin`
port, free now that it is stopped), and pin the tag you tested: `JF_TAG=sha-xxxxxxx` (see
`docker inspect ghcr.io/skalthoff/jellyfin-rs:edge -f '{{index .Config.Labels "org.opencontainers.image.revision"}}'`).

```sh
docker compose up -d jellyfin-rs
docker compose ps        # wait for (healthy)
```

**C6. Repoint NPM.** Edit proxy host **#41** (music.skalthoff.com) to
forward to `kenmore.skalthoff.com:8096`. #5 already points at 8096 and needs
no change. Keep "Websockets Support" on for both. All the hostnames now
reach the one server.

**C7. Check, then reopen.**

- [ ] Both hostnames load the web client over HTTPS and sign in.
- [ ] A play on one client shows up in Dashboard → Activity with the client's
      real IP (if it shows NPM's IP, `known_proxies` is wrong).
- [ ] One video and one album play from outside the LAN (phone on mobile data).
- [ ] Seerr: save the new server URL and API key; run a library sync.
- [ ] Jellify / Lyrebird: open the app. If it says the server changed or
      signs out, sign in again with the same account (the video server's id is
      kept, so music clients see a new server id).

Done. Keep the old containers stopped (not removed) for two weeks.

---

## Rollback

Plays, favourites and new users created on jellyfin-rs **after** the
changeover are not copied back. Everything from before is exactly as it was.

```sh
cd $STACK && docker compose down
docker update --restart=unless-stopped jellyfin jellyfin-music
docker start jellyfin jellyfin-music
```

Then set NPM proxy host #41 (music.skalthoff.com) back to port 8097. The old
servers' dirs were never mounted writable, so they need no restore. Only if
something did touch them, restore from the C3 tarball (stop the containers
first):

```sh
sudo tar -C / -xzf /mnt/speedy/backups/jellyfin-pre-rs-$STAMP.tgz
```

The ZFS snapshot is for media. Nothing in this process writes to
`/mnt/speedy` (media is mounted read-only), so you should never need
`zfs rollback`. If you do, roll back only the affected dataset, and know that
it discards *every* change on that dataset since C3, including new downloads
from Sonarr/Radarr.

---

## Lyrics database (LRCLIB dump, on the zpool)

Lyrics for songs without a lyrics file come from a local copy of the whole
LRCLIB database, and only songs it doesn't have are looked up on
lrclib.net. The copy lives on the `bulk` pool, not the NVMe: the download
is about 64 GB (gzipped) and the unpacked database is bigger, and both sit
side by side while a new one is unpacked.

Once, before the first image that knows `[lrclib_dump]`:

```sh
# Its own dataset, so it can be compressed, snapshotted or dropped alone.
sudo zfs create -o compression=zstd -o recordsize=64K -o atime=off bulk/lrclib
sudo chown 1000:1000 /mnt/speedy/lrclib      # the container's JF_UID
```

(A plain `sudo mkdir /mnt/speedy/lrclib && sudo chown 1000:1000 ...` works
too. If Docker creates the folder itself it is owned by root and the
download fails with "permission denied"; chown it and run the task again.)

Then upgrade as below with the new compose.yml (it mounts
`/mnt/speedy/lrclib` at `/lrclib`), and add to `config.toml`:

```toml
[lrclib_dump]
dir = "/lrclib"
```

The "Refresh LRCLIB lyrics database" task (Dashboard > Scheduled Tasks)
runs at startup and weekly. It downloads a newer dump only when LRCLIB has
published one, resumes an interrupted download, unpacks and indexes it,
deletes the download and the old database, then matches every song still
without lyrics. Progress is in the task's bar and in `docker logs
jellyfin-rs` (every 5%). To use a dump downloaded by hand instead, unpack
it into the folder keeping its name (`lrclib-db-dump-<date>.sqlite3`), set
`auto_download = false` under `[lrclib_dump]`, and run the task.

---

## Upgrades

Watchtower is told to skip this container. To upgrade:

```sh
cd $STACK
docker compose stop jellyfin-rs   # flushes the SQLite WAL into the .db file
sudo cp /mnt/jellyfin-ssd/jellyfin-rs/data/jellyfin-rs.db{,.bak-$(date +%Y%m%d)}
$EDITOR .env               # JF_TAG=sha-<new>
docker compose pull && docker compose up -d
docker compose ps          # (healthy)
```

To go back, set the old tag, restore the `.bak` file, and `up -d` again.

## Decommission (after two weeks)

```sh
docker rm jellyfin jellyfin-music
sudo zfs destroy -r bulk@pre-jellyfin-rs-<STAMP>
```

Keep the C3 tarball as long as you like, then the old dirs under
`/mnt/jellyfin-ssd` and `/mnt/speedy/transcodes` can go. The transcode cache
in `/mnt/jellyfin-ssd/jellyfin-rs/cache/transcode` is capped by the server
(100 GB by default), which fits the 200 GB SSD once the old dirs are gone.
