#!/usr/bin/env python3
"""Build the upstream behavior inventory: crates/jf-compat/behaviors/upstream.json.

Everything a Jellyfin client or admin can observe, as one flat list:

  endpoint  every route (method + path) the real server serves
  param     every query parameter of those routes
  enum      ItemFields, ItemSortBy, ItemFilter values the server must honour
  ws        WebSocket message types, GeneralCommand and Playstate commands
  task      scheduled tasks
  setting   ServerConfiguration, LibraryOptions, UserConfiguration keys
  policy    UserPolicy keys

Each item carries an area (the work package that owns it), the clients seen
using it, and a weight for ordering gaps. The jf-compat `behaviors` test
classifies every item against jellyfin-rs and ratchets the result; see
crates/jf-compat/behaviors/README.md.

Inputs (see the README for how to get each one):

  --openapi   /api-docs/openapi.json from a real Jellyfin 12.4 (full, untrimmed)
  --source    a checkout of skalthoff/jellyfin, for routes the OpenAPI document
              hides (HLS, legacy /Users/{userId}/... routes) and their params
  --tasks     GET /ScheduledTasks from the same real server (JSON)
  --web       the jellyfin-web dist folder served by that server
  --lyrebird  Lyrebird's core/src/client.rs (optional)
  --scenarios crates/jf-compat/scenarios
"""
import argparse
import glob
import json
import os
import re
import sys
import tomllib

# ----------------------------------------------------------------- weighting

# How much each client matters on kenmore (devices in the last 180 days,
# kenmore-media-inventory): web covers Jellyfin Web, the Android and iOS
# wrappers, webOS and Jellyfin Media Player. Swiftfin and Findroid are not
# used on kenmore, so they carry no weight.
CLIENT_WEIGHT = {
    "web": 5,
    "android-tv": 3,
    "jellify": 3,
    "lyrebird": 2,
    "seerr": 1,
}
SCENARIO_CLIENT = {
    "jellyfin-web": "web",
    "android-app": "web",
    "ios-app": "web",
    "webos": "web",
    "android-tv": "android-tv",
    "jellify": "jellify",
    "lyrebird": "lyrebird",
    "seerr": "seerr",
}

# S's priorities: movies, TV, music a close third, then recommendations.
# Areas other threads own are inventoried but reported to them, not packaged.
AREA_PRIORITY = {
    "browse": 3,        # items queries, views, names, shows, movies, search
    "userdata": 3,      # played/favourite/progress, resume
    "images": 3,
    "playback": 3,      # PlaybackInfo, streams, HLS, subtitles (owned elsewhere)
    "music": 2.5,
    "sessions": 2,      # sessions, remote control, websocket
    "users": 2,         # users, auth, quick connect, display preferences, devices
    "recommendations": 2,
    "metadata": 1,      # editors, identify, refresh, remote images
    "admin": 1,         # dashboard, config, tasks, plugins, logs, backups
    "livetv": 0.1,
    "syncplay": 0,      # dropped (S, 2026-12-04)
}

TAG_AREA = {
    "Artist": "music", "MusicGenre": "music", "Lyric": "music", "Playlist": "music",
    "Audio": "playback", "Video": "playback", "MediaInfo": "playback",
    "Subtitle": "playback", "TrickPlay": "playback", "MediaSegment": "playback",
    "DynamicHls": "playback", "HlsSegment": "playback", "VideoAttachments": "playback",
    "UniversalAudio": "playback",
    "Authentication": "users", "User": "users", "Startup": "users",
    "QuickConnect": "users", "DisplayPreference": "users", "Device": "users",
    "ApiKey": "users",
    "Backup": "admin", "Branding": "admin", "Environment": "admin",
    "Localization": "admin", "Plugin": "admin", "Package": "admin",
    "ScheduledTask": "admin", "System": "admin", "Configuration": "admin",
    "ActivityLog": "admin", "ClientLog": "admin", "Dashboard": "admin",
    "TimeSync": "admin", "LibraryStructure": "admin",
    "Channel": "livetv", "LiveTv": "livetv",
    "Collection": "browse", "Filter": "browse", "Genre": "browse",
    "Person": "browse", "Studio": "browse", "Year": "browse", "Search": "browse",
    "Show": "browse", "Movie": "browse", "Trailer": "browse", "UserView": "browse",
    "Library": "browse", "UserLibrary": "browse", "Items": "browse",
    "UserData": "userdata", "Playstate": "userdata",
    "Image": "images", "RemoteImage": "metadata", "ItemLookup": "metadata",
    "ItemUpdate": "metadata", "ItemRefresh": "metadata",
    "InstantMix": "recommendations", "Suggestion": "recommendations",
    "Session": "sessions", "SyncPlay": "syncplay",
}


def area_for(path, tag):
    p = path.lower()
    if "/similar" in p or p.endswith("/recommendations") or "instantmix" in p or "suggestions" in p:
        return "recommendations"
    if re.search(r"/(playeditems|playingitems|favoriteitems|userdata|rating)", p) or p.startswith("/useritems/") and "resume" not in p:
        return "userdata"
    if "/images" in p and tag in ("Image",) and not re.search(r"/images/[^/]+/[^/]+/(index|url)", p):
        return "images"
    if p.startswith("/users/") and ("/items" in p or "/views" in p or "/groupingoptions" in p):
        return "browse"
    if p.startswith(("/musicgenres", "/artists", "/audio/{itemid}/lyrics", "/playlists")):
        return "music"
    if p.startswith("/library/virtualfolders") or p.startswith("/library/physicalpaths"):
        return "admin"
    if p.startswith("/items/{itemid}/download") or p.startswith("/items/{itemid}/file"):
        return "playback"
    return TAG_AREA.get(tag, "browse")


# --------------------------------------------------------------- upstream

def norm_path(p):
    p = re.sub(r"\{(\w+)(:[^}]*)?\??\}", r"{\1}", p)
    return "/" + p.strip("/") if p.strip("/") else "/"


def pascal(name):
    return name[:1].upper() + name[1:]


def from_openapi(spec):
    out = {}
    for path, methods in spec["paths"].items():
        for m, op in methods.items():
            if m not in ("get", "post", "put", "delete", "head", "patch"):
                continue
            params = [pascal(p["name"]) for p in op.get("parameters", []) if p.get("in") == "query"]
            body = None
            rb = op.get("requestBody", {}).get("content", {})
            for ct, c in rb.items():
                ref = c.get("schema", {}).get("$ref") or c.get("schema", {}).get("allOf", [{}])[0].get("$ref")
                if ref:
                    body = ref.rsplit("/", 1)[1]
                break
            out[(m.upper(), norm_path(path))] = {
                "op": op.get("operationId", ""),
                "tag": (op.get("tags") or [""])[0],
                "params": params,
                "body": body,
                "deprecated": bool(op.get("deprecated")),
                "source": "openapi-12.4",
            }
    return out


SIMPLE = r"(?:bool|int|long|double|float|string|Guid|DateTime|[A-Z]\w*)\??(?:\[\])?"


def csharp_params(sig):
    """Query parameters of a controller action signature."""
    out = []
    depth = 0
    cur = ""
    for ch in sig:
        if ch in "<([":
            depth += 1
        elif ch in ">)]":
            depth -= 1
        if ch == "," and depth == 0:
            out.append(cur)
            cur = ""
        else:
            cur += ch
    if cur.strip():
        out.append(cur)
    names = []
    for p in out:
        p = p.strip()
        attrs = " ".join(re.findall(r"\[([^\]]*)\]", p))
        rest = re.sub(r"\[[^\]]*\]", "", p).split("=")[0].strip()
        parts = rest.split()
        if len(parts) < 2:
            continue
        typ, name = parts[-2], parts[-1].lstrip("@")
        bound = re.search(r'Name\s*=\s*"([^"]+)"', attrs)
        if bound:
            name = bound.group(1)
        if any(a in attrs for a in ("FromRoute", "FromBody", "FromHeader", "FromForm", "FromServices")):
            continue
        if "FromQuery" in attrs or re.fullmatch(SIMPLE, typ):
            if typ in ("CancellationToken",):
                continue
            names.append(pascal(name))
    return names


def from_source(root):
    out = {}
    for f in sorted(glob.glob(os.path.join(root, "Jellyfin.Api/Controllers/*.cs"))):
        t = open(f, encoding="utf-8-sig").read()
        ctrl = os.path.basename(f)[: -len("Controller.cs")]
        cls = t.find(" class ")
        cr = re.findall(r'\[Route\("([^"]*)"\)\]', t[:cls])
        base = cr[-1] if cr else "[controller]"
        base = base.replace("[controller]", ctrl)
        for m in re.finditer(r"((?:\s*\[[^\]]*\]\s*)+)\s*public\s+[^(]*?\s(\w+)\(", t):
            attrs, name = m.group(1), m.group(2)
            verbs = re.findall(r'Http(Get|Post|Delete|Head|Put|Patch)(?:\("([^"]*)"[^)]*\))?', attrs)
            if not verbs:
                continue
            # The signature runs to the matching parenthesis.
            i, depth = m.end(), 1
            while depth:
                depth += {"(": 1, ")": -1}.get(t[i], 0)
                i += 1
            params = csharp_params(t[m.end(): i - 1])
            obsolete = "Obsolete" in attrs
            for verb, tmpl in verbs:
                if tmpl.startswith(("/", "~/")):
                    path = tmpl.lstrip("~")
                else:
                    path = "/".join(x for x in (base.strip("/"), tmpl.strip("/")) if x)
                out[(verb.upper(), norm_path(path))] = {
                    "op": name,
                    "tag": ctrl,
                    "params": params,
                    "body": None,
                    "deprecated": obsolete,
                    "source": "fork-source",
                }
    return out


# ------------------------------------------------------------ client usage

def path_regex(path):
    """A regex for a concrete request path matching an upstream template."""
    parts = re.split(r"\{\w+\}", path.lower())
    return re.compile("^" + "[^/]+".join(re.escape(p) for p in parts) + "$")


def scenario_requests(sdir):
    seen = []
    for f in sorted(glob.glob(os.path.join(sdir, "*.toml"))):
        sc = tomllib.load(open(f, "rb"))
        client = SCENARIO_CLIENT.get(sc.get("client", ""))
        if not client:
            continue
        for st in sc.get("step", []):
            req = st.get("req", "")
            if " " not in req:
                continue
            m, p = req.split(" ", 1)
            p = p.split("?")[0]
            p = re.sub(r"\$\{[^}]+\}", "X", p)
            seen.append((client, m.upper(), p.lower(), set(k.lower() for k in re.findall(r"[?&]([^=&]+)=", req))))
    return seen


def web_evidence(webdir):
    js = ""
    for f in glob.glob(os.path.join(webdir, "*.js")):
        js += open(f, encoding="utf-8", errors="replace").read()
    # Legacy ApiClient: getUrl("Users/"+e+"/Items/"+t+"/Intros", {...}).
    legacy = []
    for m in re.finditer(r'getUrl\(((?:"[^"]*"|[^,()"]|\([^()]*\))+)', js):
        pieces = re.findall(r'"([^"]*)"', m.group(1))
        if not pieces:
            continue
        # Holes between literals stand for ids.
        expr = m.group(1)
        pat = ""
        last = 0
        for lm in re.finditer(r'"([^"]*)"', expr):
            if lm.start() > last and pat:
                pat += "X"
            pat += lm.group(1)
            last = lm.end()
        if last < len(expr.strip()) and expr.strip()[-1] != '"':
            pat += "X"
        legacy.append("/" + pat.strip("/").lower())
    # Whole paths in one literal: "Sessions/Playing/Ping".
    for m in re.finditer(r'"/?([A-Z][A-Za-z]+(?:/[A-Z][A-Za-z.0-9]+)+)"', js):
        legacy.append("/" + m.group(1).lower())
    # Babel turns `"Items/" + id + "/Images/" + t` into
    # "Items/".concat(id, "/Images/").concat(t): rebuild those as patterns.
    for m in re.finditer(r'"([A-Za-z/][^"\s]{0,80})"((?:\.concat\((?:[^()]|\([^()]*\))*\))+)', js):
        pat = m.group(1)
        for args in re.findall(r"\.concat\(((?:[^()]|\([^()]*\))*)\)", m.group(2)):
            for arg in re.split(r",(?![^()]*\))", args):
                arg = arg.strip()
                pat += arg[1:-1] if arg.startswith('"') and arg.endswith('"') else "X"
        legacy.append("/" + pat.strip("/").lower())
    # SDK calls: method names survive minification. The generated SDK calls
    # each of its own methods twice (param creator and API class), so a
    # third call is the app's.
    calls = {}
    for n in re.findall(r"\.([a-z][A-Za-z0-9]+)\(", js):
        calls[n] = calls.get(n, 0) + 1
    calls = {n for n, c in calls.items() if c >= 3}
    return legacy, calls, js


# Routes clients reach through URLs the server hands them (PlaybackInfo's
# TranscodingUrl, subtitle DeliveryUrl, trickplay manifests) rather than
# through code that names them.
SERVER_DRIVEN = [
    r"^/videos/\{itemid\}/(master|main)\.m3u8$",
    r"^/videos/\{itemid\}/hls1/",
    r"^/audio/\{itemid\}/(master|main)\.m3u8$",
    r"^/audio/\{itemid\}/hls1/",
    r"^/audio/\{itemid\}/universal$",
    r"^/(audio|videos)/\{itemid\}/stream",
    r"^/videos/\{routeitemid\}/\{routemediasourceid\}/subtitles/",
    r"^/videos/\{itemid\}/\{mediasourceid\}/subtitles/",
    r"^/videos/\{videoid\}/\{mediasourceid\}/attachments/",
    r"^/videos/\{itemid\}/trickplay/",
    r"^/items/\{itemid\}/images/\{imagetype\}",
]


def lyrebird_paths(path):
    if not path or not os.path.exists(path):
        return []
    t = open(path).read()
    out = []
    for m in re.finditer(r'"(/[A-Za-z][^"\s]*)"|format!\(\s*"(/[^"]+)"', t):
        p = m.group(1) or m.group(2)
        p = re.sub(r"\{[^}]*\}", "X", p.split("?")[0])
        out.append(p.lower())
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--openapi", required=True)
    ap.add_argument("--source", required=True)
    ap.add_argument("--tasks", required=True)
    ap.add_argument("--web", required=True)
    ap.add_argument("--lyrebird")
    ap.add_argument("--scenarios", required=True)
    ap.add_argument("-o", "--out", required=True)
    a = ap.parse_args()

    spec = json.load(open(a.openapi))
    eps = from_source(a.source)
    documented = from_openapi(spec)
    # The OpenAPI document wins where both know a route: it is 12.4's truth.
    for k, v in documented.items():
        if k in eps:
            v["op"] = v["op"] or eps[k]["op"]
        eps[k] = v

    scen = scenario_requests(a.scenarios)
    legacy, sdk_calls, _ = web_evidence(a.web)
    lyre = lyrebird_paths(a.lyrebird)

    items = []

    def add(item):
        item["weight"] = round(
            AREA_PRIORITY.get(item["area"], 1)
            * (1 + sum(CLIENT_WEIGHT[c] for c in item["clients"])),
            1,
        )
        items.append(item)

    for (method, path), e in sorted(eps.items(), key=lambda kv: (kv[0][1].lower(), kv[0][0])):
        rx = path_regex(path)
        clients = set()
        used_params = {}
        for c, m, p, qs in scen:
            if (m == method or (method == "HEAD" and m == "GET")) and rx.match(p):
                clients.add(c)
                for q in qs:
                    used_params.setdefault(q, set()).add(c)
        op = e["op"]
        sdk_name = op[:1].lower() + op[1:] if op else ""
        if (sdk_name and sdk_name in sdk_calls) or any(rx.match(l) for l in legacy):
            clients.add("web")
        if method in ("GET", "HEAD") and any(re.search(r, path.lower()) for r in SERVER_DRIVEN):
            clients.update(("web", "android-tv"))
        if method == "GET" and any(rx.match(l) for l in lyre):
            clients.add("lyrebird")
        area = area_for(path, e["tag"])
        ep_id = f"{method} {path}"
        add({
            "id": ep_id,
            "kind": "endpoint",
            "area": area,
            "op": op,
            "source": e["source"],
            "deprecated": e["deprecated"],
            "body": e["body"],
            "clients": sorted(clients),
        })
        for p in e["params"]:
            pc = sorted(used_params.get(p.lower(), set()))
            add({
                "id": f"{ep_id} ?{p}",
                "kind": "param",
                "area": area,
                "endpoint": ep_id,
                "name": p,
                # A param inherits its endpoint's clients: SDKs send what the
                # screen needs, and we can't see which from here.
                "clients": sorted(clients | set(pc)),
            })

    schemas = spec["components"]["schemas"]
    enum_area = {
        "ItemFields": "browse", "ItemSortBy": "browse", "ItemFilter": "browse",
        "GeneralCommandType": "sessions", "PlaystateCommand": "sessions",
    }
    for name, area in enum_area.items():
        for v in schemas[name]["enum"]:
            add({"id": f"{name}.{v}", "kind": "enum", "area": area, "enum": name,
                 "value": v, "clients": ["web"]})

    # WebSocket messages, from the enum's own split (server->client etc.).
    smt = open(os.path.join(a.source, "MediaBrowser.Model/Session/SessionMessageType.cs")).read()
    direction = "out"
    for line in smt.splitlines():
        if "Client -> Server" in line:
            direction = "in"
        elif "Shared" in line:
            direction = "both"
        m = re.fullmatch(r"\s*(\w+),?", line)
        if m and m.group(1) not in ("enum",):
            v = m.group(1)
            area = "syncplay" if v.startswith("SyncPlay") else (
                "livetv" if "Timer" in v else (
                    "admin" if v.startswith(("Package", "ActivityLog", "ScheduledTask", "Restart", "Server")) else "sessions"))
            add({"id": f"SessionMessageType.{v}", "kind": "ws", "area": area,
                 "value": v, "direction": direction, "clients": ["web"]})

    for t in json.load(open(a.tasks)):
        area = "livetv" if t["Category"] in ("Live TV", "Internet Channels") else "admin"
        add({"id": f"Task.{t['Key']}", "kind": "task", "area": area, "value": t["Key"],
             "name": t["Name"], "clients": ["web"]})

    for schema, kind, area in (
        ("ServerConfiguration", "setting", "admin"),
        ("LibraryOptions", "setting", "admin"),
        ("UserConfiguration", "setting", "users"),
        ("UserPolicy", "policy", "users"),
    ):
        for k in schemas[schema]["properties"]:
            add({"id": f"{schema}.{k}", "kind": kind, "area": area, "schema": schema,
                 "value": k, "clients": ["web"]})

    head = {
        "generated_from": {
            "openapi": spec["info"]["version"],
            "source": "skalthoff/jellyfin " + os.popen(f"git -C {a.source} rev-parse --short HEAD").read().strip(),
        },
        "client_weight": CLIENT_WEIGHT,
        "area_priority": AREA_PRIORITY,
    }
    # One item per line keeps diffs readable.
    with open(a.out, "w") as f:
        f.write(json.dumps(head)[:-1] + ',\n"items": [\n')
        f.write(",\n".join(json.dumps(i, separators=(",", ":")) for i in items))
        f.write("\n]}\n")
    kinds = {}
    for i in items:
        kinds[i["kind"]] = kinds.get(i["kind"], 0) + 1
    print(f"{len(items)} items: {kinds}", file=sys.stderr)


if __name__ == "__main__":
    main()
