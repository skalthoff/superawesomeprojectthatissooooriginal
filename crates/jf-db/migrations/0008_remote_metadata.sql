-- Bookkeeping for internet metadata (TMDB, MusicBrainz, ...).
--
-- The remote pass fetches metadata only for items with no row here, or
-- whose last attempt failed and is due for a retry. Items carried over
-- from Jellyfin get status 'imported' so their metadata is left as it was.
CREATE TABLE item_remote_state (
    item_id     TEXT PRIMARY KEY NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    -- 'ok' (fetched), 'not_found' (no match), 'error' (service failed),
    -- 'imported' (metadata came from Jellyfin; never fetched automatically).
    status      TEXT NOT NULL,
    fetched_at  TEXT NOT NULL,
    -- When a 'not_found' or 'error' item may be tried again.
    retry_after TEXT
) STRICT;
CREATE INDEX item_remote_state_retry ON item_remote_state(retry_after);

