-- Images of by-name items (people, artists, genres, studios), which have
-- no row in items: keyed by their by-name id (`name_id`). Shaped like
-- item_images.
CREATE TABLE name_images (
    id          TEXT NOT NULL,
    image_type  TEXT NOT NULL,
    idx         INTEGER NOT NULL DEFAULT 0,
    path        TEXT NOT NULL,
    width       INTEGER,
    height      INTEGER,
    blurhash    TEXT,
    modified_at TEXT NOT NULL,
    source      TEXT NOT NULL,
    PRIMARY KEY (id, image_type, idx)
) STRICT;
