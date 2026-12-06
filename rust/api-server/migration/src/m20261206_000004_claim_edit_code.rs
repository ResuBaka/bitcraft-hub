use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE claim_plan ADD COLUMN edit_code_hash bytea")
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "DO $$ BEGIN IF EXISTS(SELECT 1 FROM claim_plan WHERE edit_code_hash IS NOT NULL)
             THEN RAISE EXCEPTION 'Cannot remove edit-code protection from existing plans'; END IF; END $$;
             ALTER TABLE claim_plan DROP COLUMN edit_code_hash"
        ).await?;
        Ok(())
    }
}
