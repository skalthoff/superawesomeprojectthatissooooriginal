-- Keyframe times found by the Keyframe Extraction task, for files whose
-- container has no index we read on demand (anything but Matroska with
-- Cues). Keyed by path, and only valid while size and mtime match.
CREATE TABLE keyframes (
    path   TEXT PRIMARY KEY NOT NULL,
    size   INTEGER NOT NULL,
    mtime  INTEGER NOT NULL,
    -- JSON array of seconds, ascending.
    times  TEXT NOT NULL
) STRICT;
