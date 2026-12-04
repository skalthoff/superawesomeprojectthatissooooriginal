-- Subtitle downloads the "Download missing subtitles" task tried, so a
-- title with no match isn't searched again (spending the OpenSubtitles
-- quota) on every run; retried after a while.
CREATE TABLE subtitle_attempts (
    item_id   TEXT NOT NULL,
    language  TEXT NOT NULL,
    tried_at  TEXT NOT NULL,
    -- 'downloaded', 'none' (no match) or 'failed'.
    outcome   TEXT NOT NULL,
    PRIMARY KEY (item_id, language)
) STRICT;
