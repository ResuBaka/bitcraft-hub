use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // The API reads activity by claim, newest first. Keep the matching
        // claim index and the hypertable primary key on every chunk.
        manager
            .get_connection()
            .execute_unprepared(
                "DROP INDEX craft_activity_building_time_idx, craft_activity_project_idx;",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                r#"CREATE INDEX craft_activity_building_time_idx
               ON craft_activity (building_entity_id, region, "timestamp", id);
               CREATE INDEX craft_activity_project_idx
               ON craft_activity (progressive_action_entity_id, region, "timestamp", id);"#,
            )
            .await?;
        Ok(())
    }
}
