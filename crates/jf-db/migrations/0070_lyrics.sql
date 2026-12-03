-- Lyrics fetched from the internet (LRCLIB) or uploaded, for tracks with
-- no lyrics file or embedded lyrics. A row with no content records that a
-- lookup found nothing, so it isn't repeated on every view.
CREATE TABLE lyrics (
    item_id    TEXT PRIMARY KEY NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    -- 'lrclib' or 'upload'.
    source     TEXT NOT NULL,
    remote_id  TEXT,
    content    TEXT,
    fetched_at TEXT NOT NULL
) STRICT;
