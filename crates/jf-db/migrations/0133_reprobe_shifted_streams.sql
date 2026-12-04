-- Media info imported before the importer renumbered streams kept
-- Jellyfin's numbering, where sidecar subtitles come first and the file's
-- own streams are shifted up: the stored indexes point at the wrong
-- streams (a "video" index on an audio track) or past the last one. Those
-- files are probed again on the next scan.
UPDATE items SET media_probed_at = NULL
 WHERE media_info IS NOT NULL
   AND json_array_length(media_info, '$.Streams') > 0
   AND (SELECT MIN(json_extract(value, '$.Index'))
          FROM json_each(media_info, '$.Streams')) > 0;
