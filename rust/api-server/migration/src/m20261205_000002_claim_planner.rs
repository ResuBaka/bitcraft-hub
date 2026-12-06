use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "CREATE TABLE claim_plan (id TEXT PRIMARY KEY, name TEXT NOT NULL);
             CREATE TABLE claim_plan_change (
                plan TEXT NOT NULL REFERENCES claim_plan(id) ON DELETE CASCADE,
                revision INTEGER NOT NULL,
                request_id TEXT NOT NULL,
                author TEXT NOT NULL,
                created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
                layer INTEGER NOT NULL,
                x INTEGER NOT NULL,
                z INTEGER NOT NULL,
                kind TEXT NOT NULL,
                value TEXT,
                reverts INTEGER,
                PRIMARY KEY (plan, revision),
                UNIQUE (plan, request_id),
                FOREIGN KEY (plan, reverts) REFERENCES claim_plan_change(plan, revision)
             );
             CREATE UNIQUE INDEX claim_plan_revert ON claim_plan_change(plan, reverts) WHERE reverts IS NOT NULL;
             CREATE INDEX claim_plan_cell ON claim_plan_change(plan, layer, x, z, kind, revision DESC);
             CREATE VIEW claim_plan_active_change AS
                SELECT c.* FROM claim_plan_change c WHERE c.reverts IS NULL AND NOT EXISTS
                  (SELECT 1 FROM claim_plan_change r WHERE r.plan = c.plan AND r.reverts = c.revision)"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "DROP VIEW claim_plan_active_change; DROP TABLE claim_plan_change; DROP TABLE claim_plan"
        ).await?;
        Ok(())
    }
}
