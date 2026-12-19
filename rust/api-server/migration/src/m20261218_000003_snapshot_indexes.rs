use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // The atlas uses its own partial XY index for dimension 1. Housing
        // looks up interior entities by region and dimension. Vault queries
        // use the primary key (entity_id, id) or the regional index.
        manager.get_connection().execute_unprepared(
            r#"CREATE INDEX location_state_interiors ON location_state (region, dimension, entity_id)
                   WHERE dimension <> 1;
               DROP INDEX "idx-location-state-dimension";
               DROP INDEX "VaultStateCollectiblesEntityId";
               DROP INDEX "VaultStateCollectiblesId";"#,
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            r#"CREATE INDEX "idx-location-state-dimension" ON location_state (dimension);
               CREATE INDEX "VaultStateCollectiblesEntityId" ON vault_state_collectibles (entity_id);
               CREATE INDEX "VaultStateCollectiblesId" ON vault_state_collectibles (id);
               DROP INDEX location_state_interiors;"#,
        ).await?;
        Ok(())
    }
}
