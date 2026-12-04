"""Play things the same way on real Jellyfin and jellyfin-rs and diff the
watch state that follows: UserData, Continue Watching, Next Up, played
counts. usage: python3 flowdiff.py <ref base> <rs base>

Changes watch state on both servers (user admin): run on a test setup.
"""
import json, re, sys, time
import os
# Server (login and calls) is shared with pbdiff.py.
exec(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "pbdiff.py")).read().split("\nURL_KEYS")[0])

def ud(srv, iid):
    d = srv.call("GET", f"/UserItems/{iid}/UserData?userId={srv.uid}")
    return {k: d.get(k) for k in ["Played", "PlayCount", "PlaybackPositionTicks", "PlayedPercentage", "IsFavorite", "UnplayedItemCount"]}

def names(srv, path):
    r = srv.call("GET", path)
    if not isinstance(r, dict) or "Items" not in r:
        return r
    return [f'{i.get("SeriesName","")}{re.sub(r" [(][0-9]{4}[)]$", "", i["Name"])}' + (f' @{round((i.get("UserData") or {}).get("PlayedPercentage") or 0)}%' if (i.get("UserData") or {}).get("PlayedPercentage") else "") for i in r["Items"]]

def report(srv, iid, pos, stop=True, method="DirectPlay", audio=None, sub=None):
    base = {"ItemId": iid, "MediaSourceId": iid, "PlaySessionId": "flow", "CanSeek": True, "PlayMethod": method,
            "IsPaused": False, "IsMuted": False}
    if audio is not None: base["AudioStreamIndex"] = audio
    if sub is not None: base["SubtitleStreamIndex"] = sub
    srv.call("POST", "/Sessions/Playing", {**base, "PositionTicks": 0})
    srv.call("POST", "/Sessions/Playing/Progress", {**base, "PositionTicks": pos})
    if stop:
        srv.call("POST", "/Sessions/Playing/Stopped", {**base, "PositionTicks": pos})

def snapshot(srv, items):
    u = srv.uid
    return {
        "resume": names(srv, f"/UserItems/Resume?userId={u}&mediaTypes=Video&limit=12&fields=UserData"),
        "resume_audio": names(srv, f"/UserItems/Resume?userId={u}&mediaTypes=Audio&limit=12"),
        "nextup": names(srv, f"/Shows/NextUp?userId={u}&limit=24&enableResumable=false&enableRewatching=false"),
        "nextup_series": {s: names(srv, f"/Shows/NextUp?userId={u}&seriesId={items[s]['Id']}") for s in items if s.startswith("Series:")},
        "latest_movies_unplayed": None,
        "series_ud": {s: ud(srv, items[s]["Id"]) for s in items if s.startswith("Series:")},
        "ud": {k: ud(srv, v["Id"]) for k, v in items.items() if not k.startswith("Series:")},
    }

def items(srv):
    r = srv.call("GET", f"/Items?Recursive=true&IncludeItemTypes=Movie,Episode,Series,Audio&UserId={srv.uid}&Fields=RunTimeTicks")
    return {f'{i["Type"]}:{i.get("SeriesName","")}{re.sub(r" [(][0-9]{4}[)]$", "", i["Name"])}': i for i in r["Items"]}

def diff(a, b, path=""):
    out = []
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            out += diff(a.get(k), b.get(k), f"{path}.{k}")
    elif a != b:
        out.append(f"  {path}: ref={json.dumps(a)} rs={json.dumps(b)}")
    return out

ref, rs = Server(REF), Server(RS)
ri, si = items(ref), items(rs)
T = 10_000_000
L, E = "Movie:Long Movie", "Episode:Long ShowLong Show S01E0"
steps = [
    ("movie stopped at 20s of 600 (under 5%)", L, 20 * T),
    ("movie stopped at 300s (resume)", L, 300 * T),
    ("movie stopped at 580s (over 90%)", L, 580 * T),
    ("E01 stopped at 590s", E + "1", 590 * T),
    ("E02 stopped at 200s", E + "2", 200 * T),
    ("E04 finished, E03 skipped", E + "4", 595 * T),
]
for label, name, pos in steps:
    report(ref, ri[name]["Id"], pos); report(rs, si[name]["Id"], pos)
    time.sleep(1.5)
    a, b = snapshot(ref, ri), snapshot(rs, si)
    d = [l for l in diff(a, b) if "Long" in l or "resume" in l or "nextup" in l]
    print(f"== after {label}: {len(d)} differences")
    print("\n".join(d))
# A player that dies mid-show (progress, no stop), then the same device
# starts something else: Jellyfin closes the first playback.
report(ref, ri[E + "3"]["Id"], 120 * T, stop=False); report(rs, si[E + "3"]["Id"], 120 * T, stop=False)
time.sleep(1)
report(ref, ri[L]["Id"], 100 * T, stop=False); report(rs, si[L]["Id"], 100 * T, stop=False)
time.sleep(1.5)
print("== after E03 progress-only, then movie starts on the same device")
print("\n".join(l for l in diff(snapshot(ref, ri), snapshot(rs, si)) if "Long" in l or "resume" in l or "nextup" in l))
