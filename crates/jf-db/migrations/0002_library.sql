-- Libraries and the item tree the scanner builds.
--
-- Items form a tree like Jellyfin's: a library (CollectionFolder) holds
-- movies or series, a series holds seasons, a season holds episodes.
-- Extras and alternate versions hang off their owning item.

ALTER TABLE items ADD COLUMN library_id TEXT;
ALTER TABLE items ADD COLUMN series_id TEXT;
ALTER TABLE items ADD COLUMN season_id TEXT;
-- Extras (trailers, featurettes) point at the movie or series they belong to.
ALTER TABLE items ADD COLUMN owner_id TEXT;
ALTER TABLE items ADD COLUMN extra_type TEXT;
-- Alternate versions (1080p / 4K) point at the primary version.
ALTER TABLE items ADD COLUMN primary_version_id TEXT;
ALTER TABLE items ADD COLUMN is_folder INTEGER NOT NULL DEFAULT 0;
-- Seasons created from episode numbers rather than a folder on disk.
ALTER TABLE items ADD COLUMN is_virtual INTEGER NOT NULL DEFAULT 0;
-- 'VideoFile', 'Dvd' or 'BluRay' for video items.
ALTER TABLE items ADD COLUMN video_type TEXT;
-- Extra parts of a stacked (cd1/cd2) video, as a JSON array of paths.
ALTER TABLE items ADD COLUMN additional_parts TEXT;

ALTER TABLE items ADD COLUMN original_title TEXT;
ALTER TABLE items ADD COLUMN forced_sort_name TEXT;
ALTER TABLE items ADD COLUMN overview TEXT;
ALTER TABLE items ADD COLUMN tagline TEXT;
ALTER TABLE items ADD COLUMN official_rating TEXT;
ALTER TABLE items ADD COLUMN community_rating REAL;
ALTER TABLE items ADD COLUMN critic_rating REAL;
ALTER TABLE items ADD COLUMN production_year INTEGER;
ALTER TABLE items ADD COLUMN premiere_date TEXT;
ALTER TABLE items ADD COLUMN end_date TEXT;
ALTER TABLE items ADD COLUMN index_number INTEGER;
ALTER TABLE items ADD COLUMN index_number_end INTEGER;
ALTER TABLE items ADD COLUMN parent_index_number INTEGER;
ALTER TABLE items ADD COLUMN run_time_ticks INTEGER;
-- Genres, studios, tags, people, countries, collections: JSON object.
ALTER TABLE items ADD COLUMN metadata TEXT;
-- Fields the user edited by hand; rescans don't overwrite them. JSON array.
ALTER TABLE items ADD COLUMN locked_fields TEXT;

ALTER TABLE items ADD COLUMN container TEXT;
ALTER TABLE items ADD COLUMN size INTEGER;
-- The file's modification time, to skip unchanged files on rescan.
ALTER TABLE items ADD COLUMN file_modified_at TEXT;
-- ffprobe result (streams, chapters, bitrate) as JSON, and the
-- modification time it was taken at.
ALTER TABLE items ADD COLUMN media_info TEXT;
ALTER TABLE items ADD COLUMN media_probed_at TEXT;
ALTER TABLE items ADD COLUMN metadata_refreshed_at TEXT;

CREATE INDEX items_library_kind ON items(library_id, kind);
CREATE INDEX items_series ON items(series_id);
CREATE INDEX items_season ON items(season_id);
CREATE INDEX items_owner ON items(owner_id);
CREATE INDEX items_primary_version ON items(primary_version_id);

CREATE TABLE libraries (
    -- The library's CollectionFolder item.
    id              TEXT PRIMARY KEY NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    -- 'movies', 'tvshows', 'music', 'mixed', ...
    collection_type TEXT,
    -- JSON array of folder paths.
    paths           TEXT NOT NULL,
    -- Jellyfin LibraryOptions JSON.
    options         TEXT NOT NULL,
    last_scan_at    TEXT
) STRICT;

CREATE TABLE item_images (
    item_id     TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    -- Jellyfin ImageType: 'Primary', 'Backdrop', 'Logo', 'Thumb', 'Banner', ...
    image_type  TEXT NOT NULL,
    idx         INTEGER NOT NULL DEFAULT 0,
    path        TEXT NOT NULL,
    width       INTEGER,
    height      INTEGER,
    blurhash    TEXT,
    modified_at TEXT NOT NULL,
    PRIMARY KEY (item_id, image_type, idx)
) STRICT;
