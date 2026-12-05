-- Albums take their Barcode from their tracks' tags (0170 re-read the
-- tracks). The album roll-up runs only when its fingerprint changes, and
-- an unchanged file re-read restores the same fingerprint, so clear it:
-- every album rolls up once more on the next scan.
UPDATE items SET tags_read_at = NULL WHERE kind = 'MusicAlbum';
