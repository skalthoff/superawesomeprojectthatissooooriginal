"""Ask real Jellyfin and jellyfin-rs the same PlaybackInfo questions and
diff the decisions.

usage: python3 pbdiff.py <ref base> <rs base> [only-regex] > diff.txt

Both servers need user admin/pw and the same library (ui-audit/mklib.sh
plus mklib-extra.sh). For every client profile in profiles/ and every
movie, episode and track, it asks with the client's default cap, with
lower caps, with each audio track and each subtitle track picked, and
compares direct play / direct stream / transcode, the transcoding URL's
codecs and stream picks, default stream indexes, and each subtitle
stream's delivery method.
"""
import json, os, re, sys, urllib.parse, urllib.request

REF, RS = sys.argv[1], sys.argv[2]
ONLY = re.compile(sys.argv[3]) if len(sys.argv) > 3 else None
HERE = os.path.dirname(os.path.abspath(__file__))


class Server:
    def __init__(self, base, client="Jellyfin Web", device="audit"):
        self.base, self.tok = base, None
        self.client, self.device = client, device
        r = self.call("POST", "/Users/AuthenticateByName", {"Username": "admin", "Pw": "pw"})
        self.tok, self.uid = r["AccessToken"], r["User"]["Id"]

    def call(self, method, path, body=None, raw=False):
        auth = f'MediaBrowser Client="{self.client}", Device="{self.device}", DeviceId="pbaudit-{self.device}", Version="12.4.0"'
        if self.tok:
            auth += f', Token="{self.tok}"'
        data = json.dumps(body).encode() if body is not None else (b"" if method == "POST" else None)
        req = urllib.request.Request(self.base + path, method=method, data=data,
                                     headers={"Authorization": auth, "Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(req) as r:
                t = r.read()
                return t if raw else (json.loads(t) if t else None)
        except urllib.error.HTTPError as e:
            return {"__status": e.code, "__body": e.read()[:200].decode(errors="replace")}

    def items(self):
        r = self.call("GET", f"/Items?Recursive=true&IncludeItemTypes=Movie,Episode,Audio&Fields=MediaStreams,MediaSources,Path&UserId={self.uid}")
        # Real Jellyfin keeps " (2023)" in names it found no metadata for.
        return {f'{i["Type"]}:{i.get("SeriesName", "")}{re.sub(r" [(][0-9]{4}[)]$", "", i["Name"])}': i
                for i in r["Items"]}


URL_KEYS = ["VideoCodec", "AudioCodec", "AudioStreamIndex", "SubtitleStreamIndex", "SubtitleMethod",
            "MaxAudioChannels", "TranscodingMaxAudioChannels", "SegmentContainer", "Container",
            "TranscodeReasons", "Static", "allowVideoStreamCopy", "allowAudioStreamCopy", "EnableAudioVbrEncoding"]


def bucket(v):
    try:
        v = int(v)
    except (TypeError, ValueError):
        return v
    return f"~{round(v / 1e6, 1)}M" if v >= 1e6 else f"~{round(v / 1e3)}k"


def norm_url(u):
    if not u:
        return None
    p = urllib.parse.urlparse(u)
    q = {k.lower(): v for k, v in urllib.parse.parse_qsl(p.query)}
    path = re.sub(r"[0-9a-f]{32}", "<id>", p.path.lower())
    out = {"path": path}
    for k in URL_KEYS:
        if k.lower() in q:
            v = q[k.lower()]
            if k == "TranscodeReasons":
                v = ",".join(sorted(v.split(",")))
            out[k] = v
    # Each server serves its own URLs: only what they ask for matters.
    for k in ("VideoCodec", "AudioCodec"):
        if k in out:
            out[k] = out[k].split(",")[0]
    for k in ("allowVideoStreamCopy", "allowAudioStreamCopy", "EnableAudioVbrEncoding"):
        out.pop(k, None)
    out["kind"] = "hls" if "m3u8" in p.path else p.path.rsplit("/", 1)[-1].split(".")[0]
    return out


LANG = {"fra": "fre", "deu": "ger", "zho": "chi", "nld": "dut", "ces": "cze", "ell": "gre", "fas": "per",
        "isl": "ice", "mkd": "mac", "msa": "may", "ron": "rum", "slk": "slo", "sqi": "alb", "hye": "arm",
        "eus": "baq", "mya": "bur", "kat": "geo", "cym": "wel", "bod": "tib", "mri": "mao"}


def stream_keys(streams):
    """Index -> a name both servers agree on. Real Jellyfin numbers
    external subtitles first, jellyfin-rs last; clients only ever send back
    indexes the same server gave them, so only the stream matters."""
    keys, seen = {}, {}
    for st in streams:
        k = (st["Type"], bool(st.get("IsExternal")))
        n = seen.get(k, 0)
        seen[k] = n + 1
        keys[st["Index"]] = f'{st["Type"][0].lower()}{"x" if k[1] else ""}{n}'
    return keys


def norm_source(s):
    keys = stream_keys(s.get("MediaStreams", []))
    out = _norm_source(s)
    def k(v):
        try:
            return keys.get(int(v), f"?{v}")
        except (TypeError, ValueError):
            return v
    for f in ("DefaultAudioStreamIndex", "DefaultSubtitleStreamIndex"):
        out[f] = k(out[f])
    u = out["TranscodingUrl"]
    if u:
        for f in ("AudioStreamIndex", "SubtitleStreamIndex"):
            if f in u:
                u[f] = k(u[f])
    for st in out["streams"]:
        for f in ("sub", "audio"):
            if f in st:
                st[f] = k(st[f])
        if st.get("url"):
            st["url"]["path"] = re.sub(r"/subtitles/(\d+)/", lambda m: f"/subtitles/{k(m.group(1))}/", st["url"]["path"])
            st["url"]["path"] = re.sub(r"/videos/[^/]+/[^/]+/subtitles", "/videos/<id>/<id>/subtitles", st["url"]["path"])
    out["streams"].sort(key=lambda st: str(st.get("sub") or st.get("audio")))
    return out


def _norm_source(s):
    keys = ["SupportsDirectPlay", "SupportsDirectStream", "SupportsTranscoding", "TranscodingSubProtocol",
            "TranscodingContainer", "DefaultAudioStreamIndex", "DefaultSubtitleStreamIndex", "Container"]
    out = {k: s.get(k) for k in keys}
    out["TranscodeReasons"] = sorted(s.get("TranscodeReasons") or [])
    # Cosmetic: ffprobe's format list vs one name, bitrate rounding.
    out["Container"] = (s.get("Container") or "").split(",")[0].replace("mov", "mp4")
    out["TranscodingUrl"] = norm_url(s.get("TranscodingUrl"))
    if out["TranscodingUrl"]:
        out["TranscodingUrl"].pop("path")
    streams = []
    for st in s.get("MediaStreams", []):
        if st["Type"] == "Subtitle":
            streams.append({"sub": st.get("Index"), "codec": st.get("Codec"), "lang": LANG.get(st.get("Language"), st.get("Language")),
                            "ext": st.get("IsExternal"), "def": st.get("IsDefault"), "forced": st.get("IsForced"),
                            "method": st.get("DeliveryMethod"), "url": norm_url(st.get("DeliveryUrl"))})
        elif st["Type"] == "Audio":
            streams.append({"audio": st.get("Index"), "codec": st.get("Codec"), "ch": st.get("Channels"),
                            "def": st.get("IsDefault"), "lang": None if st.get("Language") == "und" else LANG.get(st.get("Language"), st.get("Language"))})
    out["streams"] = streams
    return out


def norm(resp, audio):
    if audio and isinstance(resp, dict):
        for s in resp.get("MediaSources", []):
            # Tracks: which stream is "default" doesn't matter.
            s.pop("DefaultAudioStreamIndex", None)
            for st in s.get("MediaStreams", []):
                st.pop("IsDefault", None)
    return norm_(resp)


def norm_(resp):
    if not isinstance(resp, dict) or "__status" in resp:
        return {"error": resp}
    return {"ErrorCode": resp.get("ErrorCode"),
            "sources": [norm_source(s) for s in resp.get("MediaSources", [])]}


def diff(a, b, path=""):
    out = []
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            out += diff(a.get(k), b.get(k), f"{path}.{k}")
    elif isinstance(a, list) and isinstance(b, list) and len(a) == len(b):
        for i, (x, y) in enumerate(zip(a, b)):
            out += diff(x, y, f"{path}[{i}]")
    elif a != b:
        out.append(f"  {path}: ref={json.dumps(a)} rs={json.dumps(b)}")
    return out


def cases(item):
    """(label, body extras) to ask for one item."""
    yield "default", {}
    yield "cap 8M", {"MaxStreamingBitrate": 8_000_000}
    yield "cap 1.5M", {"MaxStreamingBitrate": 1_500_000}
    if item["Type"] == "Audio":
        yield "cap 128k", {"MaxStreamingBitrate": 128_000}
        return
    streams = item.get("MediaStreams") or []
    audios = [s for s in streams if s["Type"] == "Audio"]
    if len(audios) > 1:
        for s in audios:
            yield f"audio {s['Index']}", {"AudioStreamIndex": ("map", s["Index"])}
    for s in streams:
        if s["Type"] == "Subtitle":
            yield f"sub {s['Index']} {s.get('Codec')}{' ext' if s.get('IsExternal') else ''}", {"SubtitleStreamIndex": ("map", s["Index"])}
            yield f"sub {s['Index']} cap 1.5M", {"SubtitleStreamIndex": ("map", s["Index"]), "MaxStreamingBitrate": 1_500_000}
    yield "start 30s", {"StartTimeTicks": 300_000_000}
    yield "no direct play", {"EnableDirectPlay": False}
    yield "no stream copy", {"AllowVideoStreamCopy": False, "AllowAudioStreamCopy": False}


def main():
    profiles = {f[:-5]: json.load(open(os.path.join(HERE, "profiles", f)))
                for f in sorted(os.listdir(os.path.join(HERE, "profiles"))) if f.endswith(".json")}
    ref, rs = Server(REF), Server(RS)
    ri, si = ref.items(), rs.items()
    missing = sorted(set(ri) ^ set(si))
    if missing:
        print("ITEMS ONLY ON ONE SIDE:", missing)
    total = bad = 0
    for pname, prof in profiles.items():
        for name in sorted(set(ri) & set(si)):
            item = ri[name]
            for label, extra in cases(item):
                tag = f"{pname} | {name} | {label}"
                if ONLY and not ONLY.search(tag):
                    continue
                rk = stream_keys(ri[name].get("MediaStreams") or [])
                sk = {v: i for i, v in stream_keys(si[name].get("MediaStreams") or []).items()}
                def body_for(m):
                    return {k: (m(v[1]) if isinstance(v, tuple) else v) for k, v in extra.items()}
                body = {"DeviceProfile": prof, "IsPlayback": True, "AutoOpenLiveStream": True,
                        "MaxStreamingBitrate": prof.get("MaxStreamingBitrate", 120_000_000)}
                a = norm(ref.call("POST", f"/Items/{ri[name]['Id']}/PlaybackInfo?UserId={ref.uid}", {"UserId": ref.uid, "MediaSourceId": ri[name]["Id"], **body, **body_for(lambda i: i)}), item["Type"] == "Audio")
                b = norm(rs.call("POST", f"/Items/{si[name]['Id']}/PlaybackInfo?UserId={rs.uid}", {"UserId": rs.uid, "MediaSourceId": si[name]["Id"], **body, **body_for(lambda i: sk[rk[i]])}), item["Type"] == "Audio")
                d = diff(a, b)
                total += 1
                if d:
                    bad += 1
                    print(tag)
                    print("\n".join(d))
    print(f"\n{bad} of {total} cases differ", file=sys.stderr)


main()
