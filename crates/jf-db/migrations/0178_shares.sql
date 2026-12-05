-- Public share links for library music. The page shows the item's
-- name, art and links to the same music on Spotify and Tidal, worked
-- out when the share is made; never the audio.
CREATE TABLE shares (
    token      TEXT PRIMARY KEY NOT NULL,
    user_id    TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    item_id    TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    links      TEXT NOT NULL DEFAULT '{}',
    created_at TEXT NOT NULL,
    expires_at TEXT,
    views      INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX shares_user ON shares(user_id);
