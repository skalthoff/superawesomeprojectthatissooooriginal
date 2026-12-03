-- Which episodes the intro/credits detector has looked at, and at which
-- version of the file, so it runs once per file.
CREATE TABLE segment_analysis (
    item_id     TEXT PRIMARY KEY NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    file_stamp  TEXT,
    analyzed_at TEXT NOT NULL
) STRICT;
