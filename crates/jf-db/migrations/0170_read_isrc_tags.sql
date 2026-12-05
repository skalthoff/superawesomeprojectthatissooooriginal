-- Tag reads now keep the ISRC and the release barcode as provider ids
-- (Isrc, Barcode) for matching against Spotify and Tidal. Tracks read
-- before that have neither, so their tags are read again on the next
-- scan. Locked fields stay as they are.
UPDATE items SET tags_read_at = NULL
 WHERE kind = 'Audio' AND tags_read_at IS NOT NULL AND tags_read_at <> 'failed';
