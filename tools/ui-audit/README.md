# UI audit: Jellyfin Web against jellyfin-rs and real Jellyfin

Drives the real Jellyfin Web client headlessly (Playwright) through about
100 screens and actions, once against real Jellyfin and once against
jellyfin-rs on the same media, then diffs what the page asked for: status
codes, JSON fields, console and page errors, websocket messages, and
player state (playing, position after seeks, subtitle cues).

Findings that matter become steps in
`crates/jf-compat/scenarios/web-6-ui-audit.toml`, which CI replays on every
PR. This folder is for finding the next ones.

```sh
# Sample library (needs ffmpeg with libx264/libx265).
./mklib.sh /srv/media

# Real Jellyfin, same web build the jellyfin-rs image serves.
docker run -d --name jf-ref -p 127.0.0.1:8216:8096 \
  -v /srv/media:/srv/media:ro jellyfin/jellyfin:10.11.5
docker cp jf-ref:/jellyfin/jellyfin-web /srv/web

# jellyfin-rs with web_dir = "/srv/web", metadata disabled, on :8217.
python3 setup.py http://127.0.0.1:8216   # wizard, user admin/pw, libraries
python3 setup.py http://127.0.0.1:8217

node crawl.js http://127.0.0.1:8216 ref.json &
node crawl.js http://127.0.0.1:8217 rs.json
python3 diff.py ref.json rs.json > diff.txt

# Only some steps (a regex on step names; login always runs):
node crawl.js http://127.0.0.1:8217 rs.json '^(play-|movie-)'

# Time start, seek, quality and audio switches:
node player.js http://127.0.0.1:8217 <movie id> <hevc movie id>
```

Headless Chromium plays H.264, AAC and VP9 but not HEVC or AC-3, so the
HEVC movie and the French AC-3 track exercise transcoding. Some steps fail
on both servers (the crawler's selectors, not the server); the diff only
reports what differs.
