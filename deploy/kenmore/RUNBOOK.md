# kenmore: trial, changeover and rollback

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
| `compose.yml` | Your compose/Dockge stack dir, e.g. `/opt/stacks/jellyfin-rs/compose.yml` |
| `.env.example` | Same dir, as `.env` |
| `config.toml` | `/mnt/jellyfin-ssd/jellyfin-rs/config.toml` |

All commands run on kenmore. `$STACK` is the stack dir.

> **Needs the importer.** The trial and changeover use `jellyfin-rs import`,
> which arrives with the migration importer PR. Use an image built from
> `main` after that merges (check: `docker run --rm
> ghcr.io/skalthoff/jellyfin-rs:edge --help` lists `import`). Preparation
> works with any image.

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

- Media: `compose.yml` mounts `/mnt/speedy` at `/mnt/speedy`. If either old
  container mounts media somewhere else (for example `/mnt/speedy/plex/movies`
  at `/media/movies`), add the same mapping to both services in
  `compose.yml` before importing. If the two old containers disagree on a
  path, mount the media once and remap the odd one out with
  `--map-path OLD=NEW` on the import command (for example
  `--map-path /music=/mnt/speedy/Music`, repeatable). Remapped items get new
  ids; their history is matched by path.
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

**P4. Trust nginx-proxy-manager.** Find the address NPM reaches the server from:

```sh
docker inspect npm-app-1 \
  -f '{{range $n, $c := .NetworkSettings.Networks}}{{$n}} ip={{$c.IPAddress}} gw={{$c.Gateway}}{{"\n"}}{{end}}'
```

NPM forwards to the host port, so requests arrive from the **gateway** of
NPM's network (and from its IP if you later put both on one network). Put
both in `known_proxies` in `/mnt/jellyfin-ssd/jellyfin-rs/config.toml`, e.g.
`known_proxies = ["172.20.0.1", "172.20.0.5"]`.

**P5. GPU check.** On the host, `ls -l /dev/dri/renderD128` should show group
`render`. Inside the container, once it runs:

```sh
docker exec jellyfin-rs /usr/lib/jellyfin-ffmpeg/vainfo --display drm --device /dev/dri/renderD128
docker exec jellyfin-rs jellyfin-rs transcode-selftest   # once the transcoding work has merged
```

`vainfo` should list `iHD` and HEVC/AV1 encode entrypoints. The selftest
tries QSV, VAAPI and CPU pipelines and checks keyframe alignment.

**P6. Metadata keys.** New items get metadata from TMDB with your own key
(not Jellyfin's built-in one). Keep it on kenmore only, never in the repo:

```sh
cd $STACK
install -m 600 /dev/null secrets.env
cat >> secrets.env <<'KEYS'
JELLYFIN_RS_TMDB_API_KEY=<your TMDB v3 API key>
# JELLYFIN_RS_DISCOGS_TOKEN=<optional Discogs personal token>
KEYS
```

Compose loads `secrets.env` into the container if it exists. Imported items
are never looked up again, so the key only matters for media added after
the changeover (and a full library refresh).

---

## Trial (side by side, nothing changes for anyone)

The old servers keep running on their ports; jellyfin-rs runs on **8097**
(`JF_PORT=8097` in `.env`).

**T1. Dry-run import against live copies.** The importer copies the DB files
(and any `-wal`) to a temp dir before reading, so it is safe while the old
servers run. A dry run writes nothing:

```sh
cd $STACK
docker compose run --rm importer import \
  --video /old/jellyfin --music /old/jellyfin-music --dry-run
```

Expect about 17 + 3 users (some may merge), ~38,000 played items and 325
favourites. Anything it reports as unmatched is worth a look before the real
day.

**T2. Real trial import and start.**

```sh
docker compose run --rm importer        # refuses if /data already has users
docker compose up -d jellyfin-rs
docker compose ps                       # STATUS should become "(healthy)"
```

The first scan reads every library but skips probing for imported items.
Watch it with `docker compose logs -f jellyfin-rs`.

**T3. Try it.** Open `http://kenmore:8097` and sign in with an existing
account and password. Then check:

- [ ] Home screen shows the same Continue Watching / Next Up as the old server.
- [ ] Favourites and played ticks are there, for at least two users.
- [ ] A movie and an episode direct-play in Jellyfin Web.
- [ ] A forced transcode (set quality to 4 Mbps) starts fast, and seeking
      starts quickly. `sudo intel_gpu_top` on the host (package `intel-gpu-tools`)
      shows the Video engine busy.
- [ ] An HDR title tone-maps (OpenCL) without green or washed-out frames.
- [ ] Music: browse artists/albums, play an album, lyrics show; Jellify on a
      phone pointed at `http://kenmore:8097`.
- [ ] Android TV, iOS and the LG webOS app can add the server at :8097 and play.
- [ ] Seerr: in Seerr settings, a *test* connection to `http://kenmore:8097`
      with an API key from the new dashboard succeeds (don't save it yet).

To repeat the trial with fresh data:
`docker compose down && sudo rm -rf /mnt/jellyfin-ssd/jellyfin-rs/data/* && docker compose run --rm importer`.

---

## Changeover (about 30 minutes, everyone offline)

**C1. Note the current ports and proxy hosts.** In NPM, write down each
proxy host that points at Jellyfin (the video hostname and the music
hostname) and the port each forwards to. `docker ps --format '{{.Names}} {{.Ports}}' | grep jellyfin`
shows the old ports.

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
sudo rm -rf /mnt/jellyfin-ssd/jellyfin-rs/data/*   # drop the trial database
docker compose run --rm importer
```

It must end with a summary and exit 0. If it fails, go to **Rollback**; nothing
has changed yet.

**C5. Take over the port.** Set `JF_PORT=8096` in `.env` (the old `jellyfin`
port), and pin the tag you tested: `JF_TAG=sha-xxxxxxx` (see
`docker inspect ghcr.io/skalthoff/jellyfin-rs:edge -f '{{index .Config.Labels "org.opencontainers.image.revision"}}'`).

```sh
docker compose up -d jellyfin-rs
docker compose ps        # wait for (healthy)
```

**C6. Repoint NPM.** Edit the **music** proxy host so it forwards to the same
host port as the video one (8096). The video host needs no change if it
already pointed at 8096. Enable "Websockets Support" on both. Both hostnames
now reach the one server.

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

Then set the NPM music proxy host back to the port noted in C1. The old
servers' dirs were never mounted writable, so they need no restore. Only if
something did touch them, restore from the C3 tarball (stop the containers
first):

```sh
sudo tar -C / -xzf /mnt/speedy/backups/jellyfin-pre-rs-$STAMP.tgz
```

The ZFS snapshot is for media. Nothing in this process writes to
`/mnt/speedy` (it is mounted read-only), so you should never need
`zfs rollback`. If you do, roll back only the affected dataset, and know that
it discards *every* change on that dataset since C3, including new downloads
from Sonarr/Radarr.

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
