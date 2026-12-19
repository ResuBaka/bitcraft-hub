use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                r#"
                DO $migration$
                DECLARE
                    columnstore_job record;
                BEGIN
                    ALTER TABLE public.player_experience_history SET (
                        timescaledb.enable_columnstore = true,
                        timescaledb.segmentby = 'player_id',
                        timescaledb.orderby = 'recorded_at DESC'
                    );

                    CALL add_columnstore_policy(
                        'public.player_experience_history',
                        after => INTERVAL '3 days',
                        if_not_exists => true,
                        schedule_interval => INTERVAL '1 hour'
                    );

                    SELECT job_id, config INTO STRICT columnstore_job
                    FROM timescaledb_information.jobs
                    WHERE hypertable_schema = 'public'
                      AND hypertable_name = 'player_experience_history'
                      AND proc_name = 'policy_compression';

                    -- Limit each run while it works through the existing daily chunks.
                    PERFORM alter_job(
                        columnstore_job.job_id,
                        config => columnstore_job.config || '{"maxchunks_to_compress": 1}'::jsonb
                    );
                END
                $migration$;
                "#,
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Stop future conversions without expanding already compressed chunks on disk.
        manager
            .get_connection()
            .execute_unprepared(
                "CALL remove_columnstore_policy('public.player_experience_history', if_exists => true)",
            )
            .await?;
        Ok(())
    }
}
