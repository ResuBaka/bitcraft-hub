use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "CREATE TABLE construction_recipe_building (
                recipe_id integer PRIMARY KEY, building_id integer NOT NULL
             );
             CREATE INDEX construction_recipe_building_output ON construction_recipe_building(building_id);
             CREATE VIEW player_buildable_building_desc AS SELECT b.* FROM building_desc b
               WHERE EXISTS(SELECT 1 FROM construction_recipe_building r WHERE r.building_id=b.id)"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP VIEW player_buildable_building_desc; DROP TABLE construction_recipe_building",
            )
            .await?;
        Ok(())
    }
}
