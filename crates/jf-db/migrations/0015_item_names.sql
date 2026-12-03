-- People, genres and studios of each item, out of items.metadata, so name
-- lists don't read every item's JSON. Kept current by triggers.
CREATE TABLE item_names (
    item_id     TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    kind        TEXT NOT NULL,
    name        TEXT NOT NULL,
    lname       TEXT NOT NULL,
    person_type TEXT
) STRICT;
CREATE INDEX item_names_kind ON item_names(kind, lname);
CREATE INDEX item_names_item ON item_names(item_id);

INSERT INTO item_names (item_id, kind, name, lname, person_type)
SELECT i.id, 'Person', json_extract(p.value, '$.Name'), lower(json_extract(p.value, '$.Name')),
       json_extract(p.value, '$.Type')
FROM items i, json_each(CASE WHEN json_valid(i.metadata) THEN i.metadata ELSE '{}' END, '$.People') p
WHERE p.type = 'object' AND json_extract(p.value, '$.Name') IS NOT NULL;
INSERT INTO item_names (item_id, kind, name, lname)
SELECT i.id, 'Genre', g.value, lower(g.value)
FROM items i, json_each(CASE WHEN json_valid(i.metadata) THEN i.metadata ELSE '{}' END, '$.Genres') g
WHERE g.type = 'text';
INSERT INTO item_names (item_id, kind, name, lname)
SELECT i.id, 'Studio', s.value, lower(s.value)
FROM items i, json_each(CASE WHEN json_valid(i.metadata) THEN i.metadata ELSE '{}' END, '$.Studios') s
WHERE s.type = 'text';

CREATE TRIGGER items_names_insert AFTER INSERT ON items BEGIN
    INSERT INTO item_names (item_id, kind, name, lname, person_type)
    SELECT NEW.id, 'Person', json_extract(p.value, '$.Name'), lower(json_extract(p.value, '$.Name')),
           json_extract(p.value, '$.Type')
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.People') p
    WHERE p.type = 'object' AND json_extract(p.value, '$.Name') IS NOT NULL;
    INSERT INTO item_names (item_id, kind, name, lname)
    SELECT NEW.id, 'Genre', g.value, lower(g.value)
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.Genres') g
    WHERE g.type = 'text';
    INSERT INTO item_names (item_id, kind, name, lname)
    SELECT NEW.id, 'Studio', s.value, lower(s.value)
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.Studios') s
    WHERE s.type = 'text';
END;

CREATE TRIGGER items_names_update AFTER UPDATE OF metadata ON items
WHEN NEW.metadata IS NOT OLD.metadata BEGIN
    DELETE FROM item_names WHERE item_id = NEW.id;
    INSERT INTO item_names (item_id, kind, name, lname, person_type)
    SELECT NEW.id, 'Person', json_extract(p.value, '$.Name'), lower(json_extract(p.value, '$.Name')),
           json_extract(p.value, '$.Type')
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.People') p
    WHERE p.type = 'object' AND json_extract(p.value, '$.Name') IS NOT NULL;
    INSERT INTO item_names (item_id, kind, name, lname)
    SELECT NEW.id, 'Genre', g.value, lower(g.value)
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.Genres') g
    WHERE g.type = 'text';
    INSERT INTO item_names (item_id, kind, name, lname)
    SELECT NEW.id, 'Studio', s.value, lower(s.value)
    FROM json_each(CASE WHEN json_valid(NEW.metadata) THEN NEW.metadata ELSE '{}' END, '$.Studios') s
    WHERE s.type = 'text';
END;
