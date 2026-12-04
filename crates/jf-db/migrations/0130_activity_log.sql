-- The dashboard's activity log, in Jellyfin's ActivityLog shape: sign-ins,
-- playback, user changes and failed tasks. Rows are kept for the server's
-- ActivityLogRetentionDays by the "Clean Activity Log" task.
CREATE TABLE activity_log (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    name           TEXT NOT NULL,
    overview       TEXT,
    short_overview TEXT,
    type           TEXT NOT NULL,
    -- Not a foreign key: entries outlive the items and users they name.
    item_id        TEXT,
    -- All zeros for entries about no user (as Jellyfin writes Guid.Empty).
    user_id        TEXT NOT NULL,
    date           TEXT NOT NULL,
    -- Microsoft.Extensions.Logging level name: Information, Warning, Error.
    severity       TEXT NOT NULL DEFAULT 'Information'
) STRICT;
CREATE INDEX activity_log_date ON activity_log(date);

-- When each item that still has user data was first seen gone. The
-- "User data cleanup" task forgets watch state for items gone 90 days,
-- as Jellyfin does; history for an item that comes back is kept.
CREATE TABLE user_data_detached (
    item_id TEXT PRIMARY KEY NOT NULL,
    since   TEXT NOT NULL
) STRICT;
