-- Collections (Jellyfin BoxSets). A collection is an item of kind 'BoxSet'
-- under the "Collections" folder; its members are listed here. item_id has
-- no foreign key, so membership survives an item vanishing and coming back
-- in a rescan, the same way watch history does.
CREATE TABLE collection_items (
    collection_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    item_id       TEXT NOT NULL,
    sort_order    INTEGER NOT NULL,
    PRIMARY KEY (collection_id, item_id)
) STRICT;
CREATE INDEX collection_items_item ON collection_items(item_id);
