-- Phase 0 schema.
--
-- Ids are stored as TEXT in Jellyfin's "N" GUID format so they can be
-- compared with what clients send without conversion.
-- Timestamps are RFC 3339 UTC strings.

-- Runtime settings changed through the API (server name, metadata language,
-- wizard state). One JSON value per key.
CREATE TABLE settings (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
) STRICT;

CREATE TABLE users (
    id               TEXT PRIMARY KEY NOT NULL,
    name             TEXT NOT NULL UNIQUE COLLATE NOCASE,
    -- Argon2id PHC string, NULL when the user has no password.
    password_hash    TEXT,
    -- UserPolicy and UserConfiguration as Jellyfin JSON, so new client
    -- fields round-trip without a migration.
    policy           TEXT NOT NULL DEFAULT '{}',
    configuration    TEXT NOT NULL DEFAULT '{}',
    created_at       TEXT NOT NULL,
    last_login_at    TEXT,
    last_activity_at TEXT
) STRICT;

-- One row per logged-in device. The token is what clients send back.
CREATE TABLE sessions (
    token        TEXT PRIMARY KEY NOT NULL,
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    device_id    TEXT NOT NULL,
    device_name  TEXT NOT NULL,
    client       TEXT NOT NULL,
    app_version  TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    last_used_at TEXT NOT NULL
) STRICT;
CREATE INDEX sessions_user ON sessions(user_id);
CREATE UNIQUE INDEX sessions_user_device ON sessions(user_id, device_id);

CREATE TABLE api_keys (
    token      TEXT PRIMARY KEY NOT NULL,
    name       TEXT NOT NULL,
    created_at TEXT NOT NULL
) STRICT;

-- Library items. Phase 0 only creates the table so that history and
-- external ids have something to reference; the scanner fills it later.
CREATE TABLE items (
    id         TEXT PRIMARY KEY NOT NULL,
    -- 'Movie', 'Series', 'Season', 'Episode', 'MusicAlbum', 'Audio', ...
    kind       TEXT NOT NULL,
    parent_id  TEXT REFERENCES items(id) ON DELETE CASCADE,
    name       TEXT NOT NULL,
    sort_name  TEXT NOT NULL,
    path       TEXT UNIQUE,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;
CREATE INDEX items_parent ON items(parent_id);
CREATE INDEX items_kind ON items(kind);

-- Stable outside identities (MusicBrainz, TMDB, IMDb, TVDB, ...). These keep
-- history attached through re-tagging and let us join outside data such as
-- ListenBrainz or Trakt exports.
CREATE TABLE item_external_ids (
    item_id  TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    value    TEXT NOT NULL,
    PRIMARY KEY (item_id, provider)
) STRICT;
CREATE INDEX item_external_ids_lookup ON item_external_ids(provider, value);

-- Per-user state that clients read and write directly (Jellyfin "UserData").
CREATE TABLE user_item_data (
    user_id                 TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    item_id                 TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    played                  INTEGER NOT NULL DEFAULT 0,
    play_count              INTEGER NOT NULL DEFAULT 0,
    last_played_at          TEXT,
    playback_position_ticks INTEGER NOT NULL DEFAULT 0,
    is_favorite             INTEGER NOT NULL DEFAULT 0,
    -- 0 to 10, NULL when unrated.
    rating                  REAL,
    PRIMARY KEY (user_id, item_id)
) STRICT;

-- Append-only log of what people actually watch and listen to. Upstream
-- Jellyfin keeps only a play count and last-played date; recommendations
-- need the full sequence (skips, partial plays, time of day, device).
CREATE TABLE play_events (
    id              INTEGER PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    item_id         TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    -- Groups the events of one playback, as sent by the client.
    play_session_id TEXT,
    device_id       TEXT,
    client          TEXT,
    event           TEXT NOT NULL CHECK (event IN
                        ('start', 'progress', 'pause', 'resume', 'seek',
                         'skip', 'stop', 'finish', 'favorite', 'unfavorite', 'rate')),
    position_ticks  INTEGER,
    duration_ticks  INTEGER,
    -- Free-form extras (rating value, seek origin, audio/subtitle choice).
    detail          TEXT,
    occurred_at     TEXT NOT NULL
) STRICT;
CREATE INDEX play_events_user_time ON play_events(user_id, occurred_at);
CREATE INDEX play_events_item ON play_events(item_id);

-- Computed features for recommendation (loudness, tempo, key, embeddings,
-- genre vectors). Filled by background jobs; nothing depends on it yet.
CREATE TABLE item_features (
    item_id     TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    feature     TEXT NOT NULL,
    -- Scalar features use `value`; vectors use `vector` (little-endian f32).
    value       REAL,
    vector      BLOB,
    model       TEXT NOT NULL,
    computed_at TEXT NOT NULL,
    PRIMARY KEY (item_id, feature)
) STRICT;
