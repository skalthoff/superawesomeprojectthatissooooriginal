-- Trickplay (seek-bar preview) tiles: one row per item and thumbnail
-- width, in Jellyfin's TrickplayInfos shape. The tiles themselves are JPEG
-- files under <data_dir>/trickplay, laid out as upstream lays them out.
CREATE TABLE trickplay (
    item_id         TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    width           INTEGER NOT NULL,
    height          INTEGER NOT NULL,
    tile_width      INTEGER NOT NULL,
    tile_height     INTEGER NOT NULL,
    thumbnail_count INTEGER NOT NULL,
    -- Milliseconds between thumbnails.
    interval_ms     INTEGER NOT NULL,
    -- Peak bits per second of the tiles, for the HLS playlist.
    bandwidth       INTEGER NOT NULL,
    PRIMARY KEY (item_id, width)
) STRICT;

-- Which version of each file the generator has handled (made, imported, or
-- failed on), so it runs once per file and doesn't retry a broken one
-- until the file changes.
CREATE TABLE trickplay_status (
    item_id    TEXT PRIMARY KEY NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    file_stamp TEXT,
    done_at    TEXT NOT NULL,
    -- Why it failed; NULL when it worked.
    error      TEXT
) STRICT;
