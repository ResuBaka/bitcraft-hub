use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "ALTER TABLE claim_plan_change ADD COLUMN move_group integer;
             CREATE INDEX claim_plan_move_group ON claim_plan_change(plan,move_group)
             WHERE move_group IS NOT NULL",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE claim_plan_change DROP COLUMN move_group")
            .await?;
        Ok(())
    }
}
