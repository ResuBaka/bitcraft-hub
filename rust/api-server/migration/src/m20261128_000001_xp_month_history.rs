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
                    history record;
                    weekly record;
                BEGIN
                    FOR history IN
                        SELECT * FROM (VALUES
                            ('player_xp_month_history', 'player_xp_weekly', 'player_xp_30m',
                             'bucket, player_id, skill_id, experience_gained'),
                            ('player_xp_location_month_history', 'player_xp_location_weekly', 'player_xp_location_30m',
                             'bucket, player_id, skill_id, location_status, claim_id, experience_gained')
                        ) AS sources(view_name, weekly_view, recent_view, columns)
                    LOOP
                        SELECT h.id, h.schema_name, h.table_name INTO STRICT weekly
                        FROM timescaledb_information.continuous_aggregates a
                        JOIN _timescaledb_catalog.hypertable h
                          ON h.schema_name = a.materialization_hypertable_schema
                         AND h.table_name = a.materialization_hypertable_name
                        WHERE a.view_schema = 'public' AND a.view_name = history.weekly_view;

                        -- The 30-minute aggregate has a much smaller real-time window.
                        -- Use weekly real-time data only for ended weeks that still
                        -- await a weekly refresh (e.g. the first hour on Monday).
                        EXECUTE format($view$
                            CREATE OR REPLACE VIEW public.%I AS
                            WITH bounds AS NOT MATERIALIZED (
                                SELECT time_bucket(INTERVAL '1 week', now()) AS current_week,
                                       COALESCE(_timescaledb_functions.to_timestamp(
                                           _timescaledb_functions.cagg_watermark(%s)
                                       ), '-infinity'::timestamptz) AS watermark
                            )
                            SELECT %s FROM %I.%I
                            WHERE bucket < (SELECT current_week FROM bounds)
                            UNION ALL
                            SELECT %s FROM public.%I
                            WHERE (SELECT watermark < current_week FROM bounds)
                              AND bucket >= (SELECT watermark FROM bounds)
                              AND bucket < (SELECT current_week FROM bounds)
                            UNION ALL
                            SELECT %s FROM public.%I
                            WHERE bucket >= (SELECT current_week FROM bounds)
                        $view$, history.view_name, weekly.id,
                            history.columns, weekly.schema_name, weekly.table_name,
                            history.columns, history.weekly_view,
                            history.columns, history.recent_view);
                    END LOOP;
                END
                $migration$;
                "#,
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "DROP VIEW IF EXISTS public.player_xp_month_history, public.player_xp_location_month_history",
            )
            .await?;
        Ok(())
    }
}
