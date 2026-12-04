-- A user's profile picture (Jellyfin's `ProfileImage`): the file and when
-- it last changed, which makes its cache tag.
ALTER TABLE users ADD COLUMN image_path TEXT;
ALTER TABLE users ADD COLUMN image_modified_at TEXT;

-- Names an admin gave devices on the dashboard (`/Devices/Options`).
CREATE TABLE device_options (
    device_id   TEXT PRIMARY KEY NOT NULL,
    custom_name TEXT
) STRICT;
