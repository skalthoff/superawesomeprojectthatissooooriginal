-- Intros, recaps, credits and previews within an item (Jellyfin's
-- MediaSegments, written there by Intro Skipper). Times are ticks.
CREATE TABLE media_segments (
    id          TEXT PRIMARY KEY NOT NULL,
    item_id     TEXT NOT NULL,
    -- 'Unknown', 'Commercial', 'Preview', 'Recap', 'Outro', 'Intro'
    kind        TEXT NOT NULL,
    start_ticks INTEGER NOT NULL,
    end_ticks   INTEGER NOT NULL,
    provider    TEXT
) STRICT;
CREATE INDEX media_segments_item ON media_segments(item_id);
