use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Resource spawns and removals churn millions of rows between default vacuum runs.
const TABLES: [(&str, &str); 3] = [
    ("resource_health_state", "0.02"),
    ("atlas_resource_entry", "0.02"),
    ("atlas_resource_cluster", "0.05"),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for (table, scale) in TABLES {
            db.execute_unprepared(&format!(
                "ALTER TABLE public.{table} SET (
                    autovacuum_vacuum_scale_factor = {scale},
                    autovacuum_vacuum_threshold = 10000,
                    autovacuum_analyze_scale_factor = {scale},
                    autovacuum_analyze_threshold = 10000
                )"
            ))
            .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for (table, _) in TABLES {
            db.execute_unprepared(&format!(
                "ALTER TABLE public.{table} RESET (
                    autovacuum_vacuum_scale_factor,
                    autovacuum_vacuum_threshold,
                    autovacuum_analyze_scale_factor,
                    autovacuum_analyze_threshold
                )"
            ))
            .await?;
        }
        Ok(())
    }
}
