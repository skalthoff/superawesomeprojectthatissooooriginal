-- ListenBrainz data for music recommendations, by MusicBrainz id.
-- Similar artists (Labs, session-based): each artist's list replaces the
-- last one fetched for it.
CREATE TABLE lb_similar_artists (
    artist_mbid  TEXT NOT NULL,
    similar_mbid TEXT NOT NULL,
    -- 0 to 1: the score over the best score in that artist's list.
    score        REAL NOT NULL,
    PRIMARY KEY (artist_mbid, similar_mbid)
);
-- Listens and listeners worldwide, for artists and recordings.
CREATE TABLE lb_popularity (
    -- 'artist' or 'recording'
    kind      TEXT NOT NULL,
    mbid      TEXT NOT NULL,
    listens   INTEGER NOT NULL,
    listeners INTEGER NOT NULL,
    PRIMARY KEY (kind, mbid)
);
-- When each id was last asked about (found or not), so the refresh task
-- asks again only after two weeks.
CREATE TABLE lb_fetched (
    -- 'similar', 'artist' or 'recording'
    kind       TEXT NOT NULL,
    mbid       TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    PRIMARY KEY (kind, mbid)
);
