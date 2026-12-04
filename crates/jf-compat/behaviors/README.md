# Behavior inventory

Every behavior real Jellyfin 12.4 exposes, checked against jellyfin-rs, so
gaps are found by a machine instead of by hand.

| File | What | Who writes it |
|---|---|---|
| `upstream.json` | 3,127 upstream behaviors with area, clients seen and weight | `tools/behaviors/extract_upstream.py` |
| `overrides.toml` | corrections, dropped areas, safe-to-ignore items, with reasons | people |
| `status.toml` | the ratchet: each item's status in jellyfin-rs | the `behaviors` test (bless) |
| `GAPS.md` | weighted coverage per area and every gap, heaviest first | the `behaviors` test (bless) |

## What counts as a behavior

| Kind | Items | Source |
|---|---|---|
| `endpoint` | each method + route the server answers | 12.4 OpenAPI document, plus routes it hides (HLS, legacy `/Users/{userId}/…`) from the skalthoff/jellyfin controllers |
| `param` | each query parameter of those routes | same |
| `enum` | every `ItemFields`, `ItemSortBy`, `ItemFilter`, `GeneralCommandType`, `PlaystateCommand` value | OpenAPI schemas |
| `ws` | every WebSocket `SessionMessageType` | `SessionMessageType.cs` |
| `task` | scheduled tasks by key | `GET /ScheduledTasks` on real 12.4 |
| `setting` | `ServerConfiguration`, `LibraryOptions`, `UserConfiguration` keys | OpenAPI schemas |
| `policy` | `UserPolicy` keys | OpenAPI schemas |

## How each is classified

`cargo test -p jf-compat --test behaviors` starts jellyfin-rs in-process and:

- **Routes**: requests every upstream route (ids filled with dummies). The
  router's fallback marks unrouted requests with `x-jf-unrouted`, and a 405
  means only other methods exist, so either is `missing`. A routed request
  that drops the connection (a handler panic) fails the test outright.
- **Handlers**: finds each route's handler in the `jf-api` source (`syn`), and
  calls it a `stub` when it returns a constant empty answer (`json!([])`,
  `NO_CONTENT`, an `empty_*` handler) without awaiting anything.
- **Parameters**: follows the handler's call graph through `jf-api` (calls
  resolve to the module their path names, else the caller's own module, so
  `music::list` and `items::list` stay apart) and collects the string
  arguments it passes (`q.str("ParentId")`,
  `kinds(q, "IncludeItemTypes")`). A parameter whose name never appears is
  `missing`.
- **Values, messages, tasks, settings, policy keys**: `implemented` when a
  string literal names them in the code that would act on them (`ItemFields`
  in `item_dto.rs`, `SortBy` in the sort code). Bodies of `fn default_*`
  and `#[cfg(test)]` items don't count: they name every key without acting
  on it. A key that is only stored and echoed back is `missing`: the
  behavior it controls doesn't happen.

These checks are static and simple on purpose. They over-count a little (a
parameter name used for something else counts as read) and can't tell a
correct implementation from a wrong one; the client scenarios and the UI
audit cover that. Where they're wrong, add an override with a note.

Statuses, worst to best: `missing`, `stub`, `partial` (overrides only),
`implemented`. `dropped` means deliberately not built (SyncPlay, Live TV) or
safe to ignore (output hints like `EnableImages`), and isn't counted.

## The ratchet

The test fails when any item's status drops below `status.toml`, or when the
inventory has items with no recorded status. After closing gaps:

```sh
JF_COMPAT_BLESS=1 cargo test -p jf-compat --test behaviors
```

rewrites `status.toml` and `GAPS.md`; commit both. Coverage can only go up.

## Weights

`weight = area priority × (1 + sum of client weights)`.

- Area priority follows S's order: movies and TV (browse, user data, images,
  playback) 3, music 2.5, sessions, users and recommendations 2, metadata
  and admin 1, Live TV 0.1, SyncPlay 0.
- Client weights follow kenmore's last 180 days: Jellyfin Web (with the
  Android, iOS, webOS and desktop wrappers) 5, Android TV 3, Jellify 3,
  Lyrebird 2, Seerr 1. Swiftfin and Findroid aren't used on kenmore.
- A client counts as using a route when the compat scenarios replay it, when
  the 12.4 web bundle calls it (SDK method or a built URL), when Lyrebird's
  `core/src/client.rs` names it, or when servers hand it to clients
  (`TranscodingUrl`, subtitle and trickplay URLs).

Android TV and Jellify evidence comes only from their scenarios (their
sources weren't reachable when this was generated), so their routes not yet
in a scenario show as "no client seen".

## Regenerating `upstream.json`

Only needed when moving to a new Jellyfin version or changing weights.

```sh
docker run -d --name jfref -p 127.0.0.1:8216:8096 jellyfin/jellyfin:12.4
# finish the wizard, then with an admin token:
curl -o openapi.json http://127.0.0.1:8216/api-docs/openapi.json
curl -o tasks.json -H 'Authorization: MediaBrowser Token="…"' http://127.0.0.1:8216/ScheduledTasks
docker cp jfref:/jellyfin/jellyfin-web web
curl -o client.rs https://raw.githubusercontent.com/skalthoff/lyrebird/main/core/src/client.rs

python3 tools/behaviors/extract_upstream.py --openapi openapi.json \
  --source ../jellyfin --tasks tasks.json --web web --lyrebird client.rs \
  --scenarios crates/jf-compat/scenarios -o crates/jf-compat/behaviors/upstream.json
JF_COMPAT_BLESS=1 cargo test -p jf-compat --test behaviors
```
