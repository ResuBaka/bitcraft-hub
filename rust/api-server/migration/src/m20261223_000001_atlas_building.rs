use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(include_str!("m20261223_000001_atlas_building.sql"))
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Rebuild while readers can still use both tables. Dropping the
        // triggers takes stronger locks on the sources until commit.
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE INDEX IF NOT EXISTS idx_location_state_atlas_xy
                    ON location_state (x, z, entity_id) WHERE dimension = 1;
                 DROP TRIGGER atlas_building_insert ON building_state;
                 DROP TRIGGER atlas_building_update ON building_state;
                 DROP TRIGGER atlas_building_delete ON building_state;
                 DROP TRIGGER atlas_building_truncate ON building_state;
                 DROP TRIGGER atlas_building_insert ON location_state;
                 DROP TRIGGER atlas_building_update ON location_state;
                 DROP TRIGGER atlas_building_delete ON location_state;
                 DROP TRIGGER atlas_building_truncate ON location_state;
                 DROP FUNCTION sync_atlas_building();
                 DROP TABLE atlas_building;",
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires ATLAS_BUILDING_TEST_URL; rolls back the entire schema"]
async fn atlas_building_matches_the_overworld_join() -> Result<(), DbErr> {
    use sea_orm_migration::sea_orm::{Database, DbBackend, Statement, TransactionTrait};

    let db = Database::connect(std::env::var("ATLAS_BUILDING_TEST_URL").unwrap()).await?;
    let tx = db.begin().await?;
    tx.execute_unprepared(
        "CREATE SCHEMA atlas_building_test;
         SET LOCAL search_path = atlas_building_test;
         CREATE TABLE building_state (entity_id bigint PRIMARY KEY, region smallint,
             building_description_id integer, claim_entity_id bigint);
         CREATE TABLE location_state (entity_id bigint PRIMARY KEY, region smallint,
             x bigint, z bigint, dimension bigint, chunk_index bigint);
         CREATE INDEX idx_location_state_atlas_xy ON location_state (x, z, entity_id) WHERE dimension = 1;
         INSERT INTO building_state VALUES (1,1,11), (2,1,12), (3,1,13), (4,1,14);
         INSERT INTO location_state VALUES (1,1,10,20,1), (2,2,20,30,1), (3,1,30,40,2), (5,1,50,60,1);
         CREATE VIEW expected AS
            SELECT b.entity_id, b.region, b.building_description_id, l.x, l.z
            FROM building_state b JOIN location_state l USING (entity_id, region)
            WHERE l.dimension = 1;",
    )
    .await?;
    let manager = SchemaManager::new(&tx);
    Migration.up(&manager).await?;
    let old_index = || manager.has_index("location_state", "idx_location_state_atlas_xy");
    assert!(!old_index().await?);
    assert!(
        manager
            .has_index("atlas_building", "atlas_building_xy")
            .await?
    );
    for sql in [
        "SAVEPOINT backfill",
        "INSERT INTO building_state VALUES (2,2,22), (5,1,15), (6,2,16)
         ON CONFLICT (entity_id) DO UPDATE SET region = EXCLUDED.region,
             building_description_id = EXCLUDED.building_description_id",
        "INSERT INTO location_state VALUES (3,1,31,42,1), (4,1,40,50,1), (7,2,70,80,1)
         ON CONFLICT (entity_id) DO UPDATE SET dimension = EXCLUDED.dimension,
             x = EXCLUDED.x, z = EXCLUDED.z",
        "UPDATE building_state SET building_description_id = 88 WHERE entity_id IN (1,2)",
        "UPDATE location_state SET region = 2 WHERE entity_id IN (3,4)",
        "UPDATE building_state SET region = 2 WHERE entity_id IN (1,3,4)",
        "UPDATE location_state SET dimension = 2 WHERE entity_id = 2",
        "UPDATE location_state SET dimension = 1, x = 98, z = 99 WHERE entity_id = 2",
        "UPDATE building_state SET entity_id = 7 WHERE entity_id = 3",
        "UPDATE location_state SET entity_id = 6 WHERE entity_id = 4",
        "DELETE FROM building_state WHERE region = 1",
        "DELETE FROM location_state WHERE entity_id IN (2,7)",
        "TRUNCATE building_state",
        "ROLLBACK TO backfill",
        "TRUNCATE location_state",
        "ROLLBACK TO backfill",
    ] {
        tx.execute_unprepared(sql).await?;
        let diff = tx
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                "(TABLE expected EXCEPT TABLE atlas_building)
                 UNION ALL (TABLE atlas_building EXCEPT TABLE expected) LIMIT 1",
            ))
            .await?;
        assert!(diff.is_none(), "projection differs after {sql}: {diff:?}");
    }
    Migration.down(&manager).await?;
    assert!(old_index().await?);
    assert!(!manager.has_table("atlas_building").await?);
    tx.execute_unprepared("UPDATE location_state SET x = 99; DELETE FROM building_state;")
        .await?;
    tx.rollback().await
}
