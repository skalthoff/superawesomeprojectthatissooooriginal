-- Personal mixes (My Mix n, Daily Discovery, New Arrivals): which playlist
-- holds each generated mix for each user. The recommender leaves these
-- playlists out of what it learns from, so it never learns from itself.
CREATE TABLE generated_playlists (
    user_id     TEXT NOT NULL,
    -- 'my-mix-1' .. , 'daily-discovery', 'new-arrivals'
    slot        TEXT NOT NULL,
    playlist_id TEXT NOT NULL,
    -- The name last given; a different current name means the user renamed it.
    last_name   TEXT NOT NULL,
    -- The user deleted the playlist: don't make it again.
    dismissed   INTEGER NOT NULL DEFAULT 0,
    updated_at  TEXT NOT NULL,
    PRIMARY KEY (user_id, slot)
);
CREATE INDEX generated_playlists_playlist ON generated_playlists (playlist_id);
