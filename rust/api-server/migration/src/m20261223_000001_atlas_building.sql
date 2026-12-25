CREATE TABLE atlas_building (
    entity_id bigint NOT NULL,
    region smallint NOT NULL,
    building_description_id integer NOT NULL,
    x bigint NOT NULL,
    z bigint NOT NULL
);

-- Transition tables cover COPY, bulk upserts (separate INSERT and UPDATE
-- events), and regional snapshot pruning without a trigger call per location.
CREATE FUNCTION sync_atlas_building() RETURNS trigger LANGUAGE plpgsql
SET search_path FROM CURRENT AS $$
BEGIN
    IF TG_OP = 'TRUNCATE' THEN
        TRUNCATE atlas_building;
        RETURN NULL;
    ELSIF TG_OP = 'DELETE' THEN
        IF NOT EXISTS (SELECT FROM old_rows) THEN RETURN NULL; END IF;
    ELSIF NOT EXISTS (SELECT FROM new_rows) THEN
        RETURN NULL;
    END IF;

    -- Independent workers can insert both halves of a previously absent pair.
    -- Serialize opposite sides until commit, while allowing parallel location
    -- batches and ordinary SELECTs. Lock the other source against TRUNCATE
    -- first. At the workers' READ COMMITTED isolation, the subsequent query
    -- gets a fresh snapshot after a lock wait. A fixed snapshot could miss
    -- the other half even after its commit, so reject such source writes.
    IF current_setting('transaction_isolation') IN ('repeatable read', 'serializable') THEN
        RAISE EXCEPTION 'atlas building synchronization requires READ COMMITTED writes';
    END IF;
    IF TG_TABLE_NAME = 'building_state' THEN
        LOCK TABLE location_state IN ACCESS SHARE MODE;
        LOCK TABLE atlas_building IN SHARE ROW EXCLUSIVE MODE;
    ELSE
        LOCK TABLE building_state IN ACCESS SHARE MODE;
        LOCK TABLE atlas_building IN ROW EXCLUSIVE MODE;
    END IF;

    IF TG_OP = 'DELETE' THEN
        DELETE FROM atlas_building a USING old_rows o WHERE a.entity_id = o.entity_id;
    ELSIF TG_TABLE_NAME = 'location_state' THEN
        IF TG_OP = 'UPDATE' THEN
            -- A move can invalidate the old entity, region or dimension.
            DELETE FROM atlas_building a USING old_rows o
            WHERE a.entity_id = o.entity_id AND o.dimension = 1
              AND NOT EXISTS (SELECT FROM new_rows n
                              WHERE n.entity_id = o.entity_id AND n.region = o.region AND n.dimension = 1);
        END IF;
        INSERT INTO atlas_building AS a (entity_id, region, building_description_id, x, z)
        SELECT l.entity_id, l.region, b.building_description_id, l.x, l.z
        FROM new_rows l JOIN building_state b USING (entity_id, region)
        WHERE l.dimension = 1
        ON CONFLICT (entity_id) DO UPDATE SET x = EXCLUDED.x, z = EXCLUDED.z
        WHERE (a.x, a.z) IS DISTINCT FROM (EXCLUDED.x, EXCLUDED.z);
    ELSE
        IF TG_OP = 'UPDATE' THEN
            DELETE FROM atlas_building a USING old_rows o
            WHERE a.entity_id = o.entity_id
              AND NOT EXISTS (SELECT FROM new_rows n
                              WHERE n.entity_id = o.entity_id AND n.region = o.region);
        END IF;
        -- Probe the location PK even for a whole region of new buildings.
        INSERT INTO atlas_building AS a (entity_id, region, building_description_id, x, z)
        SELECT b.entity_id, b.region, b.building_description_id, l.x, l.z
        FROM new_rows b CROSS JOIN LATERAL (
            SELECT x, z FROM location_state l
            WHERE l.entity_id = b.entity_id AND l.region = b.region AND l.dimension = 1 LIMIT 1
        ) l
        ON CONFLICT (entity_id) DO UPDATE SET building_description_id = EXCLUDED.building_description_id
        WHERE a.building_description_id IS DISTINCT FROM EXCLUDED.building_description_id;
    END IF;
    RETURN NULL;
END $$;

-- CREATE TRIGGER takes SHARE ROW EXCLUSIVE on both sources before the
-- backfill. PostgreSQL holds those locks through the migration transaction,
-- so no write can slip between the initial snapshot and trigger installation.
CREATE TRIGGER atlas_building_insert AFTER INSERT ON building_state
REFERENCING NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION sync_atlas_building();
CREATE TRIGGER atlas_building_update AFTER UPDATE ON building_state
REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION sync_atlas_building();
CREATE TRIGGER atlas_building_delete AFTER DELETE ON building_state
REFERENCING OLD TABLE AS old_rows FOR EACH STATEMENT EXECUTE FUNCTION sync_atlas_building();
CREATE TRIGGER atlas_building_truncate AFTER TRUNCATE ON building_state
FOR EACH STATEMENT EXECUTE FUNCTION sync_atlas_building();

CREATE TRIGGER atlas_building_insert AFTER INSERT ON location_state
REFERENCING NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION sync_atlas_building();
CREATE TRIGGER atlas_building_update AFTER UPDATE ON location_state
REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION sync_atlas_building();
CREATE TRIGGER atlas_building_delete AFTER DELETE ON location_state
REFERENCING OLD TABLE AS old_rows FOR EACH STATEMENT EXECUTE FUNCTION sync_atlas_building();
CREATE TRIGGER atlas_building_truncate AFTER TRUNCATE ON location_state
FOR EACH STATEMENT EXECUTE FUNCTION sync_atlas_building();

INSERT INTO atlas_building (entity_id, region, building_description_id, x, z)
SELECT b.entity_id, b.region, b.building_description_id, l.x, l.z
FROM building_state b JOIN location_state l USING (entity_id, region)
WHERE l.dimension = 1;

ALTER TABLE atlas_building ADD PRIMARY KEY (entity_id);
CREATE INDEX atlas_building_xy ON atlas_building (x, z, entity_id) INCLUDE (region, building_description_id);
ANALYZE atlas_building;

-- Only the old viewport query used this index. Drop it last: the stronger
-- lock on location_state is then held only until the migration commits.
DROP INDEX IF EXISTS idx_location_state_atlas_xy;
