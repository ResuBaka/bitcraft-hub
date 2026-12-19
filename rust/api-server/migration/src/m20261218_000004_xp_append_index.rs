use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Most observations arrive in increasing timestamp order. Inserting
        // at the right edge allows PostgreSQL's B-tree fast path and denser
        // leaf splits. Recent-first queries can scan this index backwards.
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE INDEX xp_history_time_asc ON player_experience_history (recorded_at);
             DROP INDEX player_experience_history_recorded_at_idx;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE INDEX player_experience_history_recorded_at_idx
             ON player_experience_history (recorded_at DESC);
             DROP INDEX xp_history_time_asc;",
            )
            .await?;
        Ok(())
    }
}
