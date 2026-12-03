-- Bookkeeping for metadata refreshes.

-- What local metadata (NFO, images) was last read from: a fingerprint of
-- the file and folder modification times. A rescan re-reads only items
-- whose fingerprint changed.
ALTER TABLE items ADD COLUMN local_fingerprint TEXT;
-- Where an image came from: 'local' (next to the media), 'remote'
-- (downloaded), 'imported' (carried over from Jellyfin), 'embedded'.
-- A video sharing its folder with other movies: folder-wide images and
-- NFO files are not its own.
ALTER TABLE items ADD COLUMN in_mixed_folder INTEGER NOT NULL DEFAULT 0;
ALTER TABLE item_images ADD COLUMN source TEXT NOT NULL DEFAULT 'local';
