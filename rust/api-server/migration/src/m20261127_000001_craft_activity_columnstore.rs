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
                BEGIN
                    LOCK TABLE ONLY public.craft_activity IN ACCESS EXCLUSIVE MODE;

                    -- A retry after the schema change committed must keep new events.
                    IF EXISTS (
                        SELECT 1
                        FROM timescaledb_information.hypertables
                        WHERE hypertable_schema = 'public'
                          AND hypertable_name = 'craft_activity'
                    ) THEN
                        RETURN;
                    END IF;

                    TRUNCATE TABLE public.craft_activity CONTINUE IDENTITY;

                    ALTER TABLE public.craft_activity
                        DROP CONSTRAINT craft_activity_pkey,
                        ADD PRIMARY KEY (id, "timestamp");

                    DROP INDEX public.craft_activity_claim_time_idx;
                    CREATE INDEX craft_activity_claim_latest_idx
                        ON public.craft_activity (claim_entity_id, "timestamp" DESC, id DESC);

                    PERFORM create_hypertable(
                        'public.craft_activity',
                        by_range('timestamp', INTERVAL '1 hour'),
                        create_default_indexes => false
                    );

                    ALTER TABLE public.craft_activity SET (
                        timescaledb.enable_columnstore = true,
                        timescaledb.segmentby = 'claim_entity_id',
                        timescaledb.orderby = 'timestamp DESC, id DESC'
                    );

                    CALL add_columnstore_policy(
                        'public.craft_activity',
                        after => INTERVAL '4 hours',
                        schedule_interval => INTERVAL '15 minutes'
                    );
                END
                $migration$;
                "#,
            )
            .await?;
        Ok(())
    }

    async fn down(&self, _: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Custom(
            "The craft activity columnstore migration discarded the old history and cannot be rolled back".into(),
        ))
    }
}
