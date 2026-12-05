-- What each linked account says about a listener's taste: top tracks and
-- artists, recently played, saved tracks, followed artists, mapped to
-- the library where possible. Replaced on each refresh, per account.
CREATE TABLE streaming_taste_signals (
    user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider     TEXT NOT NULL,
    kind         TEXT NOT NULL,
    rank         INTEGER NOT NULL,
    external_id  TEXT NOT NULL,
    isrc         TEXT,
    title        TEXT NOT NULL,
    artist       TEXT NOT NULL DEFAULT '',
    item_id      TEXT,
    method       TEXT,
    score        REAL,
    at           TEXT,
    refreshed_at TEXT NOT NULL
);
CREATE INDEX streaming_taste_user ON streaming_taste_signals(user_id, provider);
