"""Ask real Jellyfin and jellyfin-rs for every music track the way music
clients do (/Audio/{id}/universal) and diff what comes back.

usage: python3 audiodiff.py <ref base> <rs base> > audio.txt

For each track and each client shape below it compares the status, the
redirect target's path, the content type, whether the body is an HLS
playlist (and the playlist's own URL shape), and what ffprobe makes of the
first bytes (container, codec, channels, sample rate).
"""
import json, os, re, subprocess, sys, tempfile, urllib.error, urllib.parse, urllib.request

REF, RS = sys.argv[1], sys.argv[2]
HERE = os.path.dirname(os.path.abspath(__file__))


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k):
        return None


OPENER = urllib.request.build_opener(NoRedirect)


class Server:
    def __init__(self, base):
        self.base, self.tok = base, None
        r = json.loads(self.get("/Users/AuthenticateByName", {"Username": "admin", "Pw": "pw"})[2])
        self.tok, self.uid = r["AccessToken"], r["User"]["Id"]

    def get(self, path, body=None, head=False, limit=None):
        auth = 'MediaBrowser Client="Jellyfin Web", Device="audit", DeviceId="audiodiff", Version="12.4.0"'
        if self.tok:
            auth += f', Token="{self.tok}"'
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(self.base + path, data=data, method="HEAD" if head else ("POST" if data else "GET"),
                                     headers={"Authorization": auth, "Content-Type": "application/json"})
        try:
            r = OPENER.open(req, timeout=60)
        except urllib.error.HTTPError as e:
            r = e
        body = b"" if head else r.read(limit) if limit else r.read()
        return r.status if hasattr(r, "status") else r.code, dict(r.headers), body

    def tracks(self):
        st, _, b = self.get(f"/Items?Recursive=true&IncludeItemTypes=Audio&Fields=MediaSources&UserId={self.uid}")
        return {i["Name"]: i for i in json.loads(b)["Items"]}


def web_query(profile, uid, extra=None):
    """jellyfin-web playbackmanager getAudioStreamUrl."""
    dp = []
    for p in profile["DirectPlayProfiles"]:
        if p["Type"] != "Audio":
            continue
        for c in p["Container"].split(","):
            dp.append(f'{c}|{p["AudioCodec"]}' if p.get("AudioCodec") else c)
    tp = next(t for t in profile["TranscodingProfiles"] if t["Type"] == "Audio" and t.get("Context") == "Streaming")
    q = {"UserId": uid, "DeviceId": "audiodiff", "MaxStreamingBitrate": 140000000, "Container": ",".join(dp),
         "TranscodingContainer": tp["Container"], "TranscodingProtocol": tp.get("Protocol", "http"),
         "AudioCodec": tp["AudioCodec"], "StartTimeTicks": 0, "EnableRedirection": "true",
         "EnableRemoteMedia": "false", "EnableAudioVbrEncoding": "true"}
    q.update(extra or {})
    return q


def jellify_query(uid, extra=None):
    """Jellify / Finamp shape: a short container list and an http transcode."""
    q = {"UserId": uid, "DeviceId": "audiodiff", "MaxStreamingBitrate": 140000000,
         "Container": "mp3,aac,m4a|aac,m4b|aac,flac,alac,m4a|alac,wav,ogg|vorbis,opus,webm|opus",
         "TranscodingContainer": "mp3", "TranscodingProtocol": "http", "AudioCodec": "mp3"}
    q.update(extra or {})
    return q


def probe(data):
    if not data:
        return None
    with tempfile.NamedTemporaryFile(suffix=".bin") as f:
        f.write(data)
        f.flush()
        r = subprocess.run(["ffprobe", "-v", "error", "-of", "json", "-show_format", "-show_streams", f.name],
                           capture_output=True, text=True)
    try:
        j = json.loads(r.stdout)
    except ValueError:
        return "unprobeable"
    s = (j.get("streams") or [{}])[0]
    return {"fmt": j.get("format", {}).get("format_name"), "codec": s.get("codec_name"),
            "ch": s.get("channels"), "rate": s.get("sample_rate")}


def shape(srv, path):
    st, h, body = srv.get(path, limit=400_000)
    h = {k.lower(): v for k, v in h.items()}
    out = {"status": st, "type": (h.get("content-type") or "").split(";")[0]}
    if st in (301, 302, 307):
        loc = urllib.parse.urlparse(h.get("location", ""))
        out["location"] = re.sub(r"[0-9a-f]{32}", "<id>", loc.path.lower())
        return out
    if body.startswith(b"#EXTM3U"):
        lines = [l for l in body.decode(errors="replace").splitlines() if l and not l.startswith("#")]
        out["hls"] = [re.sub(r"[0-9a-f]{32}", "<id>", urllib.parse.urlparse(l).path.lower()) for l in lines[:2]]
        # Follow the first variant and the first segment.
        if lines:
            base = urllib.parse.urljoin(srv.base + path, lines[0])
            st2, _, b2 = srv.get(base[len(srv.base):] if base.startswith(srv.base) else base)
            segs = [l for l in b2.decode(errors="replace").splitlines() if l and not l.startswith("#")]
            out["variant"] = {"status": st2, "segments": len(segs)}
            if segs:
                seg = urllib.parse.urljoin(base, segs[0])
                st3, _, b3 = srv.get(seg[len(srv.base):])
                out["segment"] = {"status": st3, "probe": probe(b3)}
    else:
        out["probe"] = probe(body)
    return out


def main():
    profiles = {f[:-5]: json.load(open(os.path.join(HERE, "profiles", f)))
                for f in sorted(os.listdir(os.path.join(HERE, "profiles"))) if f.startswith("web-")}
    ref, rs = Server(REF), Server(RS)
    rt, st = ref.tracks(), rs.tracks()
    bad = total = 0
    for name in sorted(set(rt) & set(st)):
        cases = []
        for pn, p in profiles.items():
            cases.append((pn, lambda uid, p=p: web_query(p, uid)))
            cases.append((pn + " cap 128k", lambda uid, p=p: web_query(p, uid, {"MaxStreamingBitrate": 128000})))
        cases.append(("jellify", jellify_query))
        cases.append(("jellify cap 128k", lambda uid: jellify_query(uid, {"MaxStreamingBitrate": 128000})))
        cases.append(("jellify stereo", lambda uid: jellify_query(uid, {"MaxAudioChannels": 2})))
        for label, mk in cases:
            a = shape(ref, f"/Audio/{rt[name]['Id']}/universal?" + urllib.parse.urlencode(mk(ref.uid)))
            b = shape(rs, f"/Audio/{st[name]['Id']}/universal?" + urllib.parse.urlencode(mk(rs.uid)))
            total += 1
            if a != b:
                bad += 1
                print(f"{name} | {label}\n  ref={json.dumps(a)}\n  rs ={json.dumps(b)}")
    print(f"\n{bad} of {total} cases differ", file=sys.stderr)


main()
