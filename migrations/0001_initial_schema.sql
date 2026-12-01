-- ============================================================================
-- Thallium Initial Schema (Phase 2: Objective 5)
-- Postgres secondary index for fast sorting and querying of Minecraft
-- player inventory snapshots stored in S3/R2-style object storage.
-- ============================================================================

-- 1. Players
-- Tracks unique Minecraft players seen in playerdata snapshots.
CREATE TABLE players (
    uuid         UUID        PRIMARY KEY,
    last_seen_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- 2. Snapshots
-- Links each captured player inventory snapshot to its object storage location.
CREATE TABLE snapshots (
    id          BIGINT      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    player_uuid UUID        NOT NULL REFERENCES players(uuid) ON DELETE CASCADE,
    bucket      TEXT        NOT NULL CHECK (btrim(bucket) <> ''),
    object_key  TEXT        NOT NULL CHECK (btrim(object_key) <> ''),
    etag        TEXT        CHECK (etag IS NULL OR btrim(etag) <> ''),
    captured_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),

    CONSTRAINT uq_snapshots_bucket_object_key UNIQUE (bucket, object_key)
);

-- 3. Inventory Items
-- Flattened item entries extracted from a player's Inventory and EnderItems,
-- including recursive nested items inside shulker boxes and bundles via
-- `parent_item_id`.
CREATE TABLE inventory_items (
    id             BIGINT   GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    snapshot_id    BIGINT   NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    parent_item_id BIGINT,
    slot           SMALLINT, -- Nullable for unslotted containers (e.g., bundles)
    slot_range     TEXT     NOT NULL CHECK (
        slot_range IN (
            'hotbar',
            'main',
            'armor',
            'offhand',
            'ender_chest',
            'shulker_box',
            'bundle'
        )
    ),
    item_id        TEXT     NOT NULL CHECK (btrim(item_id) <> ''),
    count          INTEGER  NOT NULL CHECK (count > 0),

    CONSTRAINT uq_inventory_items_id_snapshot
        UNIQUE (id, snapshot_id),
    CONSTRAINT fk_inventory_items_parent_same_snapshot
        FOREIGN KEY (parent_item_id, snapshot_id)
        REFERENCES inventory_items(id, snapshot_id)
        ON DELETE CASCADE,
    CONSTRAINT chk_inventory_items_no_self_parent
        CHECK (parent_item_id <> id),
    CONSTRAINT chk_inventory_items_slot_invariants CHECK (
        (slot_range = 'hotbar'      AND parent_item_id IS NULL     AND slot BETWEEN 0 AND 8)
        OR (slot_range = 'main'        AND parent_item_id IS NULL     AND slot BETWEEN 9 AND 35)
        OR (slot_range = 'armor'       AND parent_item_id IS NULL     AND slot BETWEEN 100 AND 103)
        OR (slot_range = 'offhand'     AND parent_item_id IS NULL     AND slot = -106)
        OR (slot_range = 'ender_chest' AND parent_item_id IS NULL     AND slot BETWEEN 0 AND 26)
        OR (slot_range = 'shulker_box' AND parent_item_id IS NOT NULL AND slot BETWEEN 0 AND 26)
        OR (slot_range = 'bundle'      AND parent_item_id IS NOT NULL AND slot IS NULL)
    )
);

-- 4. Item Components
-- Modern Minecraft data components (or translated legacy NBT tag metadata)
-- attached to an inventory item.
CREATE TABLE item_components (
    id                BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    inventory_item_id BIGINT NOT NULL REFERENCES inventory_items(id) ON DELETE CASCADE,
    component_key     TEXT   NOT NULL CHECK (btrim(component_key) <> ''),
    component_value   JSONB  NOT NULL,

    CONSTRAINT uq_item_components_item_key UNIQUE (inventory_item_id, component_key)
);

-- ============================================================================
-- Indexes
-- Optimized for filtering, sorting, container traversal, and FK joins/cascades.
-- ============================================================================

-- Snapshots: filter by player, sort by capture time, check etag deduplication
CREATE INDEX idx_snapshots_player_uuid_captured_at
    ON snapshots (player_uuid, captured_at DESC);

CREATE INDEX idx_snapshots_captured_at
    ON snapshots (captured_at DESC);

CREATE INDEX idx_snapshots_player_uuid_etag
    ON snapshots (player_uuid, etag)
    WHERE etag IS NOT NULL;

-- Inventory items: unique slot invariants, FK/traversal, and filter/sort queries
CREATE UNIQUE INDEX uq_inventory_items_top_level_slot
    ON inventory_items (snapshot_id, slot_range, slot)
    WHERE parent_item_id IS NULL AND slot IS NOT NULL;

CREATE UNIQUE INDEX uq_inventory_items_nested_slot
    ON inventory_items (parent_item_id, slot)
    WHERE parent_item_id IS NOT NULL AND slot IS NOT NULL;

CREATE INDEX idx_inventory_items_snapshot_slot_range_slot
    ON inventory_items (snapshot_id, slot_range, slot);

CREATE INDEX idx_inventory_items_parent_item_id
    ON inventory_items (parent_item_id)
    WHERE parent_item_id IS NOT NULL;

CREATE INDEX idx_inventory_items_item_id_snapshot_id
    ON inventory_items (item_id, snapshot_id);

-- Item components: component key/value lookups
-- (inventory_item_id lookups are covered by uq_item_components_item_key)
CREATE INDEX idx_item_components_component_key
    ON item_components (component_key);

CREATE INDEX idx_item_components_value_gin
    ON item_components USING GIN (component_value);
