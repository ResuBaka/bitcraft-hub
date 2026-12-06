use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "ALTER TABLE claim_plan ADD COLUMN grid_x integer NOT NULL DEFAULT 0,
               ADD COLUMN grid_z integer NOT NULL DEFAULT 0, ADD COLUMN grid_version integer NOT NULL DEFAULT 0;
             CREATE TABLE claim_plan_alignment (
               plan text REFERENCES claim_plan(id) ON DELETE CASCADE, claim bigint NOT NULL,
               world_x integer NOT NULL, world_z integer NOT NULL, PRIMARY KEY(plan,claim));
             CREATE TABLE claim_plan_part (
               plan text NOT NULL, layer integer NOT NULL, parent integer NOT NULL, PRIMARY KEY(plan,layer),
               FOREIGN KEY(plan,layer) REFERENCES claim_plan_change(plan,revision) ON DELETE CASCADE,
               FOREIGN KEY(plan,parent) REFERENCES claim_plan_change(plan,revision) ON DELETE CASCADE);
             CREATE TABLE claim_plan_live (
               plan text NOT NULL, layer integer NOT NULL, claim bigint NOT NULL,
               snapshot jsonb NOT NULL, version bigint NOT NULL DEFAULT 1,
               checked_at timestamptz NOT NULL DEFAULT now(), lease bigint NOT NULL DEFAULT 0, error text,
               PRIMARY KEY(plan,layer), FOREIGN KEY(plan,layer) REFERENCES claim_plan_change(plan,revision) ON DELETE CASCADE,
               FOREIGN KEY(plan,claim) REFERENCES claim_plan_alignment(plan,claim) ON DELETE CASCADE);"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "DO $$ BEGIN IF EXISTS(SELECT 1 FROM claim_plan_live) THEN RAISE EXCEPTION 'Cannot downgrade tracked claim layers'; END IF; END $$;
             DROP TABLE claim_plan_live; DROP TABLE claim_plan_part; DROP TABLE claim_plan_alignment;
             ALTER TABLE claim_plan DROP COLUMN grid_x, DROP COLUMN grid_z, DROP COLUMN grid_version;"
        ).await?;
        Ok(())
    }
}
