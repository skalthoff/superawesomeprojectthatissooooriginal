# Playback audit: PlaybackInfo decisions against real Jellyfin

Asks real Jellyfin and jellyfin-rs the same `PlaybackInfo` questions for
real client device profiles and diffs the answers: direct play / stream /
transcode, transcode codecs and containers, the starting audio and
subtitle tracks, and each subtitle's delivery method.

```sh
../ui-audit/mklib.sh /srv/media && ./mklib-extra.sh /srv/media
# Start both servers and run ../ui-audit/setup.py against each (README there).
python3 pbdiff.py http://127.0.0.1:8216 http://127.0.0.1:8217 > diff.txt
python3 pbdiff.py <ref> <rs> 'android-tv \| Movie:Subs'   # some cases only
```

Profiles (`profiles/`): `web-chrome.json` is captured from headless
Chromium (`node capture_web.js <ref> <video id> <track id> out.json`);
`android-tv.json` and `android-app.json` are written by `gen_profiles.py`
from the clients' own profile builders.

Stream indexes differ by design: real Jellyfin numbers sidecar subtitles
first, jellyfin-rs numbers the file's streams as ffmpeg does and sidecars
last. The diff names streams by type and order instead.

Known, accepted differences: top-level `TranscodeReasons` (12.4 leaves it
empty), codec lists in transcoding URLs, `Container` spelling, and DTS
in Chrome (12.4 says direct play, which Chrome can't decode).

## Watch state

`flowdiff.py <ref> <rs>` plays items the same way on both (start, progress,
stop at various points, a player that dies and the device moving on) and
diffs UserData, Continue Watching and Next Up after each step. Needs items
longer than 5 minutes ("Long Movie", "Long Show"; see the script).
Firefox's profile (`web-firefox.json`) is Chromium with a Firefox user agent,
since Firefox can't be downloaded here; Jellyfin Web's Firefox branches
(no MKV direct play) are what matter.

## Versions

`versioncheck.js <base> <item id>...` opens an item with several files in
the real Jellyfin Web, picks each entry of the "Version" menu in turn,
presses play and prints the menu, the `MediaSourceId` sent with
PlaybackInfo and the stream, and the size of the video that played. Run
it against both servers on a library with `Movie - 2160p.mkv`-style
versions and episode versions (`Show S01E01 - 1080p.mkv`,
`Show S01E01 - 720p.mkv`). Jellyfin Web sends the pick in the URL for
movies and in the PlaybackInfo body for episodes.
