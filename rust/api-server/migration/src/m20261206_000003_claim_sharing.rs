use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "ALTER TABLE claim_plan ADD COLUMN owner_key text UNIQUE;
             CREATE TABLE claim_plan_share (
               link text PRIMARY KEY, plan text NOT NULL REFERENCES claim_plan(id) ON DELETE CASCADE,
               role text NOT NULL CHECK(role IN ('view','edit')), UNIQUE(plan,role),
               salt text, verifier bytea, attempted_at timestamptz,
               CHECK ((salt IS NULL) = (verifier IS NULL)));
             CREATE TABLE claim_plan_share_session (
               link text NOT NULL REFERENCES claim_plan_share(link) ON DELETE CASCADE,
               token_hash bytea NOT NULL, expires timestamptz NOT NULL, PRIMARY KEY(link,token_hash));"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "DO $$ BEGIN IF EXISTS(SELECT 1 FROM claim_plan WHERE owner_key IS NOT NULL)
             THEN RAISE EXCEPTION 'Cannot downgrade managed claim plans'; END IF; END $$;
             DROP TABLE claim_plan_share_session; DROP TABLE claim_plan_share; ALTER TABLE claim_plan DROP COLUMN owner_key;"
        ).await?;
        Ok(())
    }
}
