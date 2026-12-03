-- Watch history must outlive the items it is about. A file that is moved,
-- re-encoded or briefly missing gets its item removed by a scan; with a
-- cascading foreign key that also erased every user's played state and play
-- log for it. Rows now stay put and re-attach when an item with the same id
-- returns (same path), or are re-bound by provider ids.

CREATE TABLE user_item_data_new (
    user_id                 TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    item_id                 TEXT NOT NULL,
    played                  INTEGER NOT NULL DEFAULT 0,
    play_count              INTEGER NOT NULL DEFAULT 0,
    last_played_at          TEXT,
    playback_position_ticks INTEGER NOT NULL DEFAULT 0,
    is_favorite             INTEGER NOT NULL DEFAULT 0,
    rating                  REAL,
    -- Last audio/subtitle choice, as Jellyfin remembers per item.
    audio_stream_index      INTEGER,
    subtitle_stream_index   INTEGER,
    PRIMARY KEY (user_id, item_id)
) STRICT;
INSERT INTO user_item_data_new
    (user_id, item_id, played, play_count, last_played_at,
     playback_position_ticks, is_favorite, rating)
SELECT user_id, item_id, played, play_count, last_played_at,
       playback_position_ticks, is_favorite, rating
FROM user_item_data;
DROP TABLE user_item_data;
ALTER TABLE user_item_data_new RENAME TO user_item_data;
CREATE INDEX user_item_data_item ON user_item_data(item_id);
CREATE INDEX user_item_data_last_played ON user_item_data(user_id, last_played_at);

CREATE TABLE play_events_new (
    id              INTEGER PRIMARY KEY,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    item_id         TEXT NOT NULL,
    play_session_id TEXT,
    device_id       TEXT,
    client          TEXT,
    event           TEXT NOT NULL CHECK (event IN
                        ('start', 'progress', 'pause', 'resume', 'seek',
                         'skip', 'stop', 'finish', 'favorite', 'unfavorite', 'rate')),
    position_ticks  INTEGER,
    duration_ticks  INTEGER,
    detail          TEXT,
    occurred_at     TEXT NOT NULL
) STRICT;
INSERT INTO play_events_new SELECT * FROM play_events;
DROP TABLE play_events;
ALTER TABLE play_events_new RENAME TO play_events;
CREATE INDEX play_events_user_time ON play_events(user_id, occurred_at);
CREATE INDEX play_events_item ON play_events(item_id);

-- Jellyfin Web's per-view settings (sort order, view type, home sections),
-- stored as the client sends them.
CREATE TABLE display_preferences (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    id      TEXT NOT NULL,
    client  TEXT NOT NULL,
    value   TEXT NOT NULL,
    PRIMARY KEY (user_id, id, client)
) STRICT;
