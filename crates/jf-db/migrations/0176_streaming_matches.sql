-- Spotify/Tidal tracks matched to library tracks. One row per service
-- track, matched or not, so later syncs reuse it. Manual picks are never
-- overwritten by the matcher.
CREATE TABLE streaming_matches (
    provider    TEXT NOT NULL,
    external_id TEXT NOT NULL,
    item_id     TEXT REFERENCES items(id) ON DELETE SET NULL,
    method      TEXT,
    score       REAL,
    isrc        TEXT,
    title       TEXT NOT NULL,
    artist      TEXT NOT NULL DEFAULT '',
    album       TEXT,
    duration_ms INTEGER,
    manual      INTEGER NOT NULL DEFAULT 0,
    matched_at  TEXT NOT NULL,
    PRIMARY KEY (provider, external_id)
);
CREATE INDEX streaming_matches_item ON streaming_matches(item_id);
CREATE INDEX streaming_matches_isrc ON streaming_matches(isrc);

-- MusicBrainz recordings for an ISRC, so a library track tagged with a
-- recording id but no ISRC can still be found. Empty list = none known.
CREATE TABLE isrc_recordings (
    isrc       TEXT PRIMARY KEY NOT NULL,
    recordings TEXT NOT NULL,
    fetched_at TEXT NOT NULL
);

-- Likes as they stood on both sides after the last favourites sync, so
-- the next sync can tell "unliked here" from "liked there".
CREATE TABLE streaming_favourites (
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider    TEXT NOT NULL,
    item_id     TEXT NOT NULL,
    external_id TEXT NOT NULL,
    PRIMARY KEY (user_id, provider, item_id)
);
