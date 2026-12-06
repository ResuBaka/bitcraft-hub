use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "ALTER TABLE claim_plan ADD COLUMN cols integer NOT NULL DEFAULT 32,
                ADD COLUMN rows integer NOT NULL DEFAULT 32;
             ALTER TABLE claim_plan_change ADD COLUMN building_id integer, ADD COLUMN direction integer, ADD COLUMN perimeter integer[];
             CREATE OR REPLACE VIEW claim_plan_active_change AS
                SELECT c.* FROM claim_plan_change c WHERE c.reverts IS NULL AND COALESCE(
                    (SELECT r.redo FROM claim_plan_change r WHERE r.plan = c.plan AND r.reverts = c.revision
                     ORDER BY r.revision DESC LIMIT 1), true);"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DO $$ BEGIN IF EXISTS (SELECT 1 FROM claim_plan WHERE cols <> 32 OR rows <> 32)
                OR EXISTS (SELECT 1 FROM claim_plan_change WHERE building_id IS NOT NULL)
                THEN RAISE EXCEPTION 'Cannot downgrade plans with variable grids or building footprints'; END IF; END $$;
             DROP VIEW claim_plan_active_change;
             ALTER TABLE claim_plan_change DROP COLUMN building_id, DROP COLUMN direction, DROP COLUMN perimeter;
             CREATE VIEW claim_plan_active_change AS
                SELECT c.* FROM claim_plan_change c WHERE c.reverts IS NULL AND COALESCE(
                    (SELECT r.redo FROM claim_plan_change r WHERE r.plan = c.plan AND r.reverts = c.revision
                     ORDER BY r.revision DESC LIMIT 1), true);
             ALTER TABLE claim_plan DROP COLUMN cols, DROP COLUMN rows;",
            )
            .await?;
        Ok(())
    }
}
