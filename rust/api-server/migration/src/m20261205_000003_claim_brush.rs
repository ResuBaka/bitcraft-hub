use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "ALTER TABLE claim_plan_change ADD COLUMN cells integer[],
                ADD COLUMN editor text, ADD COLUMN redo boolean NOT NULL DEFAULT false;
             DROP INDEX claim_plan_revert;
             CREATE INDEX claim_plan_toggle ON claim_plan_change(plan, reverts, revision DESC) WHERE reverts IS NOT NULL;
             CREATE OR REPLACE VIEW claim_plan_active_change AS
                SELECT c.* FROM claim_plan_change c WHERE c.reverts IS NULL AND COALESCE(
                    (SELECT r.redo FROM claim_plan_change r WHERE r.plan = c.plan AND r.reverts = c.revision
                     ORDER BY r.revision DESC LIMIT 1), true)"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Older versions cannot represent a grouped stroke or repeated undo/redo.
        manager.get_connection().execute_unprepared(
            "DO $$ BEGIN IF EXISTS (SELECT 1 FROM claim_plan_change WHERE cells IS NOT NULL OR redo)
                THEN RAISE EXCEPTION 'Cannot downgrade a plan containing brush or redo history'; END IF; END $$;
             DROP VIEW claim_plan_active_change;
             DROP INDEX claim_plan_toggle;
             ALTER TABLE claim_plan_change DROP COLUMN cells, DROP COLUMN editor, DROP COLUMN redo;
             CREATE UNIQUE INDEX claim_plan_revert ON claim_plan_change(plan, reverts) WHERE reverts IS NOT NULL;
             CREATE VIEW claim_plan_active_change AS
                SELECT c.* FROM claim_plan_change c WHERE c.reverts IS NULL AND NOT EXISTS
                  (SELECT 1 FROM claim_plan_change r WHERE r.plan = c.plan AND r.reverts = c.revision)"
        ).await?;
        Ok(())
    }
}
