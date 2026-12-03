-- Names that clients treat as items (people, genres, studios), so an id
-- from a BaseItemDto's People/GenreItems/Studios can be turned back into
-- a name. Rebuilt from items.metadata by Db::sync_names.
CREATE TABLE names (
    id   TEXT PRIMARY KEY NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL
) STRICT;
