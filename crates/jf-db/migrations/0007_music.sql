-- Music: tracks' album and tag bookkeeping, artist and genre links,
-- lyrics, and playlists.

-- For tracks: the MusicAlbum folder they belong to.
ALTER TABLE items ADD COLUMN album_id TEXT;
-- The file modification time the audio tags were last read at, so a
-- rescan reads only new or changed files.
ALTER TABLE items ADD COLUMN tags_read_at TEXT;
-- A lyrics file next to the track (`Song.lrc`), when there is one.
ALTER TABLE items ADD COLUMN lyric_path TEXT;
-- For albums: which track (id and modification time) the embedded cover
-- art was last looked for in.
ALTER TABLE items ADD COLUMN embedded_art_from TEXT;
CREATE INDEX items_album ON items(album_id);
-- A hash of everything the scanner said about an item last time. A rescan
-- skips writing items whose hash is unchanged, which on a music library of
-- 180,000 items is most of the time a scan takes.
ALTER TABLE items ADD COLUMN scan_fingerprint TEXT;

-- Artists, album artists and genres of tracks and albums, in tag order.
-- `target_id` is the MusicArtist or MusicGenre item: the artist's folder
-- when the library has one with that name, otherwise a by-name item with
-- the id upstream gives it. No foreign key on it: links belong to the
-- track, and are re-pointed when an artist folder comes or goes.
CREATE TABLE item_links (
    item_id   TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    link_type TEXT NOT NULL CHECK (link_type IN ('Artist', 'AlbumArtist', 'Genre')),
    position  INTEGER NOT NULL,
    target_id TEXT NOT NULL,
    -- The name as tagged.
    name      TEXT NOT NULL,
    PRIMARY KEY (item_id, link_type, position)
) STRICT;
CREATE INDEX item_links_target ON item_links(target_id, link_type);

-- Playlists. Each is also an item (kind 'Playlist', no library), which
-- holds its name and images; this table holds the rest.
CREATE TABLE playlists (
    id            TEXT PRIMARY KEY NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    owner_user_id TEXT REFERENCES users(id) ON DELETE SET NULL,
    -- 'Audio', 'Video' or NULL for mixed.
    media_type    TEXT,
    -- Upstream's OpenAccess: every user can see it.
    is_public     INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
) STRICT;
CREATE INDEX playlists_owner ON playlists(owner_user_id);

CREATE TABLE playlist_shares (
    playlist_id TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    can_edit    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (playlist_id, user_id)
) STRICT;
CREATE INDEX playlist_shares_user ON playlist_shares(user_id);

CREATE TABLE playlist_items (
    playlist_id TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    -- Jellyfin's PlaylistItemId, in "N" format.
    entry_id    TEXT NOT NULL,
    position    INTEGER NOT NULL,
    -- No foreign key: an entry outlives a rescan that briefly loses its
    -- item, and is re-linked by path when the item's id changes.
    item_id     TEXT NOT NULL,
    item_path   TEXT,
    PRIMARY KEY (playlist_id, entry_id)
) STRICT;
CREATE INDEX playlist_items_order ON playlist_items(playlist_id, position);
CREATE INDEX playlist_items_item ON playlist_items(item_id);
