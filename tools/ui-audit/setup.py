import json, sys, time, urllib.request, urllib.parse
base = sys.argv[1]; media = sys.argv[2] if len(sys.argv) > 2 else "/srv/media"
AUTH = 'MediaBrowser Client="Jellyfin Web", Device="Setup", DeviceId="audit-setup", Version="10.11.5"'
tok = None
def call(method, path, body=None):
    h = {"Authorization": AUTH + (f', Token="{tok}"' if tok else ""), "Content-Type": "application/json"}
    r = urllib.request.Request(base + path, method=method, headers=h, data=json.dumps(body).encode() if body is not None else (b"" if method == "POST" else None))
    with urllib.request.urlopen(r) as resp:
        t = resp.read()
        return json.loads(t) if t else None
call("POST", "/Startup/Configuration", {"ServerName": "audit", "UICulture": "en-US", "MetadataCountryCode": "US", "PreferredMetadataLanguage": "en"})
call("GET", "/Startup/User")
call("POST", "/Startup/User", {"Name": "admin", "Password": "pw"})
call("POST", "/Startup/RemoteAccess", {"EnableRemoteAccess": True, "EnableAutomaticPortMapping": False})
call("POST", "/Startup/Complete")
tok = call("POST", "/Users/AuthenticateByName", {"Username": "admin", "Pw": "pw"})["AccessToken"]
for name, ct, sub in [("Movies", "movies", "movies"), ("Shows", "tvshows", "tv"), ("Music", "music", "music")]:
    call("POST", f"/Library/VirtualFolders?name={name}&collectionType={ct}&refreshLibrary=false",
         {"LibraryOptions": {"EnableRealtimeMonitor": False, "PathInfos": [{"Path": f"{media}/{sub}"}]}})
call("POST", "/Library/Refresh")
for t, n in [("Movie", 4), ("Episode", 8), ("Audio", 7), ("MusicAlbum", 3)]:
    for i in range(180):
        r = call("GET", f"/Items?Recursive=true&IncludeItemTypes={t}")
        if r["TotalRecordCount"] >= n: break
        time.sleep(1)
    print(t, r["TotalRecordCount"])
time.sleep(10)
print(tok)
