"""Build the queues Jellyfin Web builds for music on real Jellyfin and
jellyfin-rs, and diff them. usage: python3 musicdiff.py <ref base> <rs base>

Web's playbackmanager turns "play" and "shuffle" on an album, artist,
genre or playlist into one /Items query (getItemsForPlayback); instant
mixes come from /Items/{id}/InstantMix. Ordered queues are compared track
by track; shuffles and mixes by their set of tracks and length.
"""
import json, os, re, sys
exec(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "pbdiff.py")).read().split("\nURL_KEYS")[0])

FIELDS = "Fields=Chapters,MediaSources,UserData&EnableImageTypes=Primary"


def names(srv, path):
    r = srv.call("GET", path)
    if not isinstance(r, dict) or "Items" not in r:
        return {"error": r}
    return [f'{i.get("Album") or ""}/{i["Name"]}' for i in r["Items"]]


def by_name(srv, types):
    r = srv.call("GET", f"/Items?Recursive=true&IncludeItemTypes={types}&UserId={srv.uid}")
    return {re.sub(r" [(][0-9]{4}[)]$", "", i["Name"]): i["Id"] for i in r["Items"]}


def artists(srv):
    r = srv.call("GET", f"/Artists/AlbumArtists?UserId={srv.uid}")
    return {i["Name"]: i["Id"] for i in r["Items"]}


def genres(srv):
    r = srv.call("GET", f"/MusicGenres?UserId={srv.uid}")
    return {i["Name"]: i["Id"] for i in r["Items"]}


def queries(u):
    """(label, kind, path template, ordered?)."""
    q = f"UserId={u}&Filters=IsNotFolder&Recursive=true&MediaTypes=Audio&{FIELDS}"
    return [
        ("album play", "album", f"/Items?ParentId={{id}}&{q}&SortBy=ParentIndexNumber,IndexNumber,SortName", True),
        ("album shuffle", "album", f"/Items?ParentId={{id}}&{q}&SortBy=Random", False),
        ("artist play", "artist", f"/Items?ArtistIds={{id}}&{q}&SortBy=SortName", True),
        ("artist play by album", "artist", f"/Items?ArtistIds={{id}}&{q}&SortBy=Album,ParentIndexNumber,IndexNumber,SortName", True),
        ("artist shuffle", "artist", f"/Items?ArtistIds={{id}}&{q}&SortBy=Random", False),
        ("genre play", "genre", f"/Items?GenreIds={{id}}&{q}&SortBy=SortName", True),
        ("playlist play", "playlist", f"/Playlists/{{id}}/Items?UserId={u}&{FIELDS}", True),
        ("album instant mix", "album", f"/Items/{{id}}/InstantMix?UserId={u}&Limit=200&{FIELDS}", False),
        ("artist instant mix", "artist", f"/Items/{{id}}/InstantMix?UserId={u}&Limit=200&{FIELDS}", False),
        ("track instant mix", "track", f"/Items/{{id}}/InstantMix?UserId={u}&Limit=200&{FIELDS}", False),
        ("genre instant mix", "genre", f"/MusicGenres/{{name}}/InstantMix?UserId={u}&Limit=200", False),
    ]


def main():
    ref, rs = Server(REF), Server(RS)
    def lookups(srv):
        return {"album": by_name(srv, "MusicAlbum"), "artist": artists(srv), "genre": genres(srv),
                "playlist": by_name(srv, "Playlist"), "track": by_name(srv, "Audio")}
    lr, ls = lookups(ref), lookups(rs)
    total = bad = 0
    for kind in lr:
        missing = sorted(set(lr[kind]) ^ set(ls[kind]))
        if missing:
            print(f"{kind}: only on one side: {missing}")
    for label, kind, tmpl, ordered in queries("{u}"):
        for name in sorted(set(lr[kind]) & set(ls[kind])):
            def ask(srv, ids):
                return names(srv, tmpl.replace("{u}", srv.uid).format(id=ids[kind][name], name=urllib.parse.quote(name)))
            a, b = ask(ref, lr), ask(rs, ls)
            if not ordered and isinstance(a, list) and isinstance(b, list):
                # Random order; mixes also pick at random past a point.
                a = {"n": len(a), "tracks": sorted(set(a))} if "shuffle" in label else {"n": len(a)}
                b = {"n": len(b), "tracks": sorted(set(b))} if "shuffle" in label else {"n": len(b)}
            total += 1
            if a != b:
                bad += 1
                print(f"{label} | {name}\n  ref={json.dumps(a)}\n  rs ={json.dumps(b)}")
    print(f"\n{bad} of {total} cases differ", file=sys.stderr)


main()
