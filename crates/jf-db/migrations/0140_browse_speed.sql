-- Browsing a kenmore-sized library (200k items, most of them tracks) read
-- every matching item row, and item rows are wide (ffprobe JSON, metadata).
-- These indexes let the common lists, counts and name lists be answered
-- from indexes alone.

-- Visible items (no extras, no alternate versions) by library and kind, in
-- name order: library pages, their counts, and the unplayed filter.
CREATE INDEX items_browse
    ON items(library_id, kind, COALESCE(forced_sort_name, sort_name), id, is_virtual)
    WHERE owner_id IS NULL AND primary_version_id IS NULL;
-- The same across libraries: resume, favourites, search by kind.
CREATE INDEX items_kind_visible
    ON items(kind, COALESCE(forced_sort_name, sort_name), id)
    WHERE owner_id IS NULL AND primary_version_id IS NULL;
-- The recommender's change check reads the newest update.
CREATE INDEX items_updated ON items(updated_at);
-- Continue watching: the few items each user is part way through.
CREATE INDEX user_item_data_resume ON user_item_data(user_id)
    WHERE playback_position_ticks > 0;

-- Name lists (genres, people, studios) filter on the kind, library and
-- extra-ness of the item each name is on. Copy those onto item_names so the
-- lists don't look up every item.
ALTER TABLE item_names ADD COLUMN item_kind TEXT;
ALTER TABLE item_names ADD COLUMN library_id TEXT;
ALTER TABLE item_names ADD COLUMN is_extra INTEGER NOT NULL DEFAULT 0;
UPDATE item_names AS n
SET item_kind = i.kind, library_id = i.library_id, is_extra = i.owner_id IS NOT NULL
FROM items i
WHERE i.id = n.item_id;

DROP INDEX item_names_kind;
CREATE INDEX item_names_list
    ON item_names(kind, lname, is_extra, item_kind, library_id, person_type, name);
CREATE INDEX item_names_by_item_kind
    ON item_names(kind, item_kind, lname, is_extra, library_id, person_type, name);

DROP TRIGGER items_names_insert;
DROP TRIGGER items_names_update;

CREATE TRIGGER items_names_insert AFTER INSERT ON items BEGIN
    INSERT INTO item_names (item_id, kind, name, lname, person_type, item_kind, library_id, is_extra)
    SELECT NEW.id, 'Person', json_extract(p.value, '$.Name'), lower(json_extract(p.value, '$.Name')),
           json_extract(p.value, '$.Type'), NEW.kind, NEW.library_id, NEW.owner_id IS NOT NULL
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.People') p
    WHERE p.type = 'object' AND json_extract(p.value, '$.Name') IS NOT NULL;
    INSERT INTO item_names (item_id, kind, name, lname, item_kind, library_id, is_extra)
    SELECT NEW.id, 'Genre', g.value, lower(g.value), NEW.kind, NEW.library_id, NEW.owner_id IS NOT NULL
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.Genres') g
    WHERE g.type = 'text';
    INSERT INTO item_names (item_id, kind, name, lname, item_kind, library_id, is_extra)
    SELECT NEW.id, 'Studio', s.value, lower(s.value), NEW.kind, NEW.library_id, NEW.owner_id IS NOT NULL
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.Studios') s
    WHERE s.type = 'text';
END;

CREATE TRIGGER items_names_update AFTER UPDATE OF metadata ON items
WHEN NEW.metadata IS NOT OLD.metadata BEGIN
    DELETE FROM item_names WHERE item_id = NEW.id;
    INSERT INTO item_names (item_id, kind, name, lname, person_type, item_kind, library_id, is_extra)
    SELECT NEW.id, 'Person', json_extract(p.value, '$.Name'), lower(json_extract(p.value, '$.Name')),
           json_extract(p.value, '$.Type'), NEW.kind, NEW.library_id, NEW.owner_id IS NOT NULL
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.People') p
    WHERE p.type = 'object' AND json_extract(p.value, '$.Name') IS NOT NULL;
    INSERT INTO item_names (item_id, kind, name, lname, item_kind, library_id, is_extra)
    SELECT NEW.id, 'Genre', g.value, lower(g.value), NEW.kind, NEW.library_id, NEW.owner_id IS NOT NULL
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.Genres') g
    WHERE g.type = 'text';
    INSERT INTO item_names (item_id, kind, name, lname, item_kind, library_id, is_extra)
    SELECT NEW.id, 'Studio', s.value, lower(s.value), NEW.kind, NEW.library_id, NEW.owner_id IS NOT NULL
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.Studios') s
    WHERE s.type = 'text';
END;

-- An item that moves library, changes kind or becomes an extra takes its
-- names along.
CREATE TRIGGER items_names_place AFTER UPDATE OF kind, library_id, owner_id ON items
WHEN NEW.kind IS NOT OLD.kind OR NEW.library_id IS NOT OLD.library_id
     OR (NEW.owner_id IS NULL) IS NOT (OLD.owner_id IS NULL) BEGIN
    UPDATE item_names
    SET item_kind = NEW.kind, library_id = NEW.library_id, is_extra = NEW.owner_id IS NOT NULL
    WHERE item_id = NEW.id;
END;

ANALYZE;
