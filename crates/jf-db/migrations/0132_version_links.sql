-- Versions merged by hand (`POST /Videos/MergeVersions`, upstream's
-- LinkedAlternateVersions): the alternate's link to its primary outlives
-- rescans, which otherwise set `items.primary_version_id` from the file
-- names alone.
CREATE TABLE version_links (
    alt_id     TEXT PRIMARY KEY NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    primary_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE
) STRICT;
CREATE INDEX version_links_primary ON version_links(primary_id);
