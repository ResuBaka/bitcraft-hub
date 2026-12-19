use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        // TimescaleDB requires the initial continuous aggregate refresh to run outside a transaction.
        Some(false)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for sql in [
            r#"
            CREATE MATERIALIZED VIEW IF NOT EXISTS public.player_xp_1m
            WITH (
                timescaledb.continuous,
                timescaledb.materialized_only = false,
                timescaledb.create_group_indexes = false,
                timescaledb.chunk_interval = '1 hour'
            ) AS
            SELECT time_bucket(INTERVAL '1 minute', recorded_at) AS bucket,
                   player_id, skill_id, location_status, claim_id,
                   SUM(experience::bigint - previous_experience::bigint)::bigint AS total_experience_gained,
                   SUM(COALESCE(attributed_experience, experience::bigint - previous_experience::bigint))::bigint AS location_experience_gained
            FROM public.player_experience_history
            WHERE previous_experience IS NOT NULL OR attributed_experience IS NOT NULL
            GROUP BY 1, 2, 3, 4, 5
            WITH NO DATA
            "#,
            "CREATE INDEX IF NOT EXISTS player_xp_1m_player_time_idx ON public.player_xp_1m (player_id, bucket DESC)",
            "CREATE INDEX IF NOT EXISTS player_xp_1m_claim_time_idx ON public.player_xp_1m (claim_id, bucket DESC) WHERE location_status = 'claim'",
            // Seed the visible hour plus its five-minute lookback before switching the API.
            r#"
            CALL refresh_continuous_aggregate(
                'public.player_xp_1m',
                time_bucket(INTERVAL '1 minute', now()) - INTERVAL '70 minutes',
                time_bucket(INTERVAL '1 minute', now()) - INTERVAL '1 minute'
            )
            "#,
            r#"
            SELECT add_continuous_aggregate_policy(
                'public.player_xp_1m',
                start_offset => INTERVAL '3 hours',
                end_offset => INTERVAL '1 minute',
                schedule_interval => INTERVAL '1 minute',
                if_not_exists => true
            )
            "#,
            r#"
            SELECT add_retention_policy(
                'public.player_xp_1m',
                drop_after => INTERVAL '6 hours',
                schedule_interval => INTERVAL '1 hour',
                if_not_exists => true
            )
            "#,
        ] {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP MATERIALIZED VIEW IF EXISTS public.player_xp_1m")
            .await?;
        Ok(())
    }
}
