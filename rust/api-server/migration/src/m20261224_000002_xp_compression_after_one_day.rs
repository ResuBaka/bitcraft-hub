use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

async fn set_compression_after(manager: &SchemaManager<'_>, days: u32) -> Result<(), DbErr> {
    // Keep the existing hourly job and its one-chunk limit.
    manager
        .get_connection()
        .execute_unprepared(&format!(
            r#"
            DO $migration$
            DECLARE
                xp_job record;
            BEGIN
                SELECT job_id, config INTO STRICT xp_job
                FROM timescaledb_information.jobs
                WHERE hypertable_schema = 'public'
                  AND hypertable_name = 'player_experience_history'
                  AND proc_name = 'policy_compression'
                  AND config ? 'compress_after';

                PERFORM alter_job(
                    xp_job.job_id,
                    config => xp_job.config || jsonb_build_object('compress_after', INTERVAL '{days} days')
                );
            END
            $migration$;
            "#
        ))
        .await?;
    Ok(())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        set_compression_after(manager, 1).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Existing compressed chunks stay compressed.
        set_compression_after(manager, 3).await
    }
}
