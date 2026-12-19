//! Complete fixed-width regional snapshots. Keep a single batch in the worker;
//! PostgreSQL compares the staged rows and prunes the region atomically.
use entity::{
    building_state, experience_state, passive_craft_state, placeables::placeable_state,
    shared::Region, traveler_task_state,
};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement, TransactionTrait};

pub(crate) struct Snapshot<M> {
    table: &'static str,
    keys: &'static [&'static str],
    values: &'static [&'static str],
    insert: fn(&[M]) -> Statement,
}

pub(crate) const TASKS: Snapshot<traveler_task_state::Model> = Snapshot {
    table: "traveler_task_state",
    keys: &["entity_id"],
    values: &["player_entity_id", "traveler_id", "task_id", "completed"],
    insert: |rows| {
        arrays!(
            rows,
            "INSERT INTO pg_temp.sync_stage SELECT * FROM unnest(
        $1::bigint[], $2::bigint[], $3::integer[], $4::integer[], $5::boolean[])",
            |r| r.entity_id,
            r.player_entity_id,
            r.traveler_id,
            r.task_id,
            r.completed
        )
    },
};

pub(crate) const BUILDINGS: Snapshot<building_state::Model> = Snapshot {
    table: "building_state",
    keys: &["entity_id"],
    values: &[
        "claim_entity_id",
        "direction_index",
        "building_description_id",
        "constructed_by_player_entity_id",
    ],
    insert: |rows| {
        arrays!(
            rows,
            "INSERT INTO pg_temp.sync_stage SELECT * FROM unnest(
        $1::bigint[], $2::bigint[], $3::integer[], $4::integer[], $5::bigint[])",
            |r| r.entity_id,
            r.claim_entity_id,
            r.direction_index,
            r.building_description_id,
            r.constructed_by_player_entity_id
        )
    },
};

pub(crate) const PLACEABLES: Snapshot<placeable_state::Model> = Snapshot {
    table: "placeable_state",
    keys: &["entity_id"],
    values: &["owner_entity_id", "placeable_id"],
    insert: |rows| {
        arrays!(
            rows,
            "INSERT INTO pg_temp.sync_stage SELECT * FROM unnest(
        $1::bigint[], $2::bigint[], $3::integer[])",
            |r| r.entity_id,
            r.owner_entity_id,
            r.placeable_id
        )
    },
};

pub(crate) const EXPERIENCE: Snapshot<experience_state::Model> = Snapshot {
    table: "experience_state",
    keys: &["entity_id", "skill_id"],
    values: &["experience"],
    insert: |rows| {
        arrays!(
            rows,
            "INSERT INTO pg_temp.sync_stage SELECT * FROM unnest(
        $1::bigint[], $2::integer[], $3::integer[])",
            |r| r.entity_id,
            r.skill_id,
            r.experience
        )
    },
};

pub(crate) const PASSIVE: Snapshot<passive_craft_state::Model> = Snapshot {
    table: "passive_craft_state",
    keys: &["entity_id"],
    values: &[
        "owner_entity_id",
        "recipe_id",
        "building_entity_id",
        "\"timestamp\"",
        "status",
        "slot",
    ],
    // The presence array distinguishes a null slot from slot zero.
    insert: |rows| {
        arrays!(
            rows,
            "INSERT INTO pg_temp.sync_stage
        SELECT id, owner, recipe, building, ts, st, CASE WHEN has_slot THEN slot_value END
        FROM unnest($1::bigint[], $2::bigint[], $3::integer[], $4::bigint[],
                    $5::timestamptz[], $6::smallint[], $7::bigint[], $8::boolean[])
        AS b(id, owner, recipe, building, ts, st, slot_value, has_slot)",
            |r| r.entity_id,
            r.owner_entity_id,
            r.recipe_id,
            r.building_entity_id,
            r.timestamp,
            r.status,
            r.slot.unwrap_or_default(),
            r.slot.is_some()
        )
    },
};

impl<M: Send> Snapshot<M> {
    pub(crate) async fn reconcile(
        &self,
        db: &DatabaseConnection,
        region: Region,
        batch_size: usize,
        mut rows: impl Iterator<Item = M> + Send,
    ) -> Result<(), DbErr> {
        // Only internal static identifiers enter the SQL. The region and every
        // incoming value are bound parameters, not interpolated into the text.
        let table = self.table;
        let keys = self.keys.join(", ");
        let columns = format!("{keys}, {}", self.values.join(", "));
        let tx = db.begin().await?;
        tx.execute_unprepared(&format!(
            "CREATE TEMP TABLE sync_stage ON COMMIT DROP AS SELECT {columns} FROM {table} WITH NO DATA"
        )).await?;
        let limit = batch_size.clamp(1, 3000);
        let mut batch = Vec::with_capacity(limit);
        loop {
            batch.extend(rows.by_ref().take(limit));
            if batch.is_empty() {
                break;
            }
            let inserted = tx.execute_raw((self.insert)(&batch)).await?;
            if inserted.rows_affected() != batch.len() as u64 {
                return Err(DbErr::Custom(format!("incomplete {table} snapshot batch")));
            }
            batch.clear();
        }
        // On first load the target PK already validates the entire stage,
        // including duplicates across batches. Avoid a second index, analyze,
        // two joins and speculative conflict checks. A concurrent insert can
        // invalidate the empty-table hint: roll back to the savepoint and
        // reconcile normally (which also rejects duplicate input keys).
        if !db.is_mock_connection()
            && tx
                .query_one_raw(Statement::from_string(
                    DbBackend::Postgres,
                    format!("SELECT 1 FROM {table} LIMIT 1"),
                ))
                .await?
                .is_none()
        {
            let first = tx.begin().await?;
            let insert = Statement::from_sql_and_values(
                DbBackend::Postgres,
                format!(
                    "INSERT INTO {table} ({columns}, region) SELECT src.*, $1 FROM pg_temp.sync_stage src"
                ),
                [region.into()],
            );
            match first.execute_raw(insert).await {
                Ok(_) => {
                    first.commit().await?;
                    return tx.commit().await;
                }
                Err(e)
                    if matches!(
                        e.sql_err(),
                        Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
                    ) =>
                {
                    first.rollback().await?;
                }
                Err(e) => return Err(e),
            }
        }
        // Reject duplicate keys across batches before any change to the target.
        tx.execute_unprepared(&format!(
            "CREATE UNIQUE INDEX ON pg_temp.sync_stage ({keys})"
        ))
        .await?;
        tx.execute_unprepared("ANALYZE pg_temp.sync_stage").await?;

        let qualified = |prefix: &str| {
            self.values
                .iter()
                .map(|col| format!("{prefix}.{col}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let old = qualified("old");
        let src = qualified("src");
        let updates = self
            .values
            .iter()
            .map(|col| format!("{col} = EXCLUDED.{col}"))
            .collect::<Vec<_>>()
            .join(", ");
        // Joining within the region skips unchanged rows without locking them.
        // A key previously owned by another region still hits the global conflict.
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "INSERT INTO {table} ({columns}, region)
             SELECT src.*, $1 FROM pg_temp.sync_stage src
             LEFT JOIN {table} old ON old.region = $1 AND {join}
             WHERE old.entity_id IS NULL OR ({old}) IS DISTINCT FROM ({src})
             ON CONFLICT ({keys}) DO UPDATE SET {updates}, region = EXCLUDED.region",
                join = self.join("old")
            ),
            [region.into()],
        ))
        .await?;
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "DELETE FROM {table} dst WHERE dst.region = $1 AND NOT EXISTS
                (SELECT FROM pg_temp.sync_stage src WHERE {})",
                self.join("dst")
            ),
            [region.into()],
        ))
        .await?;
        tx.commit().await
    }

    fn join(&self, alias: &str) -> String {
        self.keys
            .iter()
            .map(|key| format!("{alias}.{key} = src.{key}"))
            .collect::<Vec<_>>()
            .join(" AND ")
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires FIXED_SHAPE_TEST_DATABASE_URL; uses temporary tables"]
async fn staged_snapshots_move_keys_skip_unchanged_and_rollback_on_duplicates() -> anyhow::Result<()>
{
    use sea_orm::{ConnectOptions, Database, sqlx};
    let mut opts = ConnectOptions::new(std::env::var("FIXED_SHAPE_TEST_DATABASE_URL")?);
    opts.max_connections(1).set_schema_search_path("pg_temp");
    let db = Database::connect(opts).await?;
    db.execute_unprepared(
        "CREATE TEMP TABLE experience_state (entity_id bigint, skill_id integer, experience integer NOT NULL,
            region smallint NOT NULL, PRIMARY KEY(entity_id, skill_id));
         INSERT INTO experience_state VALUES (1,1,1,7),(1,2,2,7),(2,1,3,7),(2,2,4,8),(3,2,5,8);
         CREATE TEMP TABLE passive_craft_state (entity_id bigint PRIMARY KEY, owner_entity_id bigint, recipe_id int,
            building_entity_id bigint, timestamp timestamptz, status smallint, slot bigint, region smallint)"
    ).await?;
    let pool = db.get_postgres_connection_pool();
    let read = || {
        sqlx::query_as::<_, (i64,i32,i32,i16,String)>(
        "SELECT entity_id,skill_id,experience,region,ctid::text FROM experience_state ORDER BY 1,2"
    ).fetch_all(pool)
    };
    let initial = read().await?;
    let xp = |entity_id, skill_id, experience| experience_state::Model {
        entity_id,
        skill_id,
        experience,
        region: 7,
    };
    // The empty-table optimization must still reject duplicates across
    // separate batches and leave the target empty.
    db.execute_unprepared(
        "CREATE TEMP TABLE traveler_task_state (
        entity_id bigint PRIMARY KEY, player_entity_id bigint, traveler_id int,
        task_id int, completed boolean, region smallint)",
    )
    .await?;
    let task = traveler_task_state::Model {
        entity_id: 1,
        player_entity_id: 2,
        traveler_id: 3,
        task_id: 4,
        completed: false,
        region: 7,
    };
    assert!(
        TASKS
            .reconcile(&db, 7, 1, [task.clone(), task.clone()].into_iter())
            .await
            .is_err()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM traveler_task_state")
            .fetch_one(pool)
            .await?,
        0
    );
    TASKS.reconcile(&db, 7, 1, [task].into_iter()).await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM traveler_task_state WHERE region=7")
            .fetch_one(pool)
            .await?,
        1
    );
    let rows = [xp(1, 1, 1), xp(2, 2, -7), xp(4, 3, 9)];
    EXPERIENCE.reconcile(&db, 7, 2, rows.into_iter()).await?;
    let saved = read().await?;
    assert_eq!(saved[0], initial[0]);
    assert!(saved.iter().map(|r| (r.0, r.1, r.2, r.3)).eq([
        (1, 1, 1, 7),
        (2, 2, -7, 7),
        (3, 2, 5, 8),
        (4, 3, 9, 7)
    ]));
    assert!(
        EXPERIENCE
            .reconcile(&db, 7, 1, [xp(1, 1, 4), xp(1, 1, 5)].into_iter())
            .await
            .is_err()
    );
    assert_eq!(read().await?, saved);
    EXPERIENCE.reconcile(&db, 7, 1, std::iter::empty()).await?;
    assert_eq!(read().await?, [initial[4].clone()]);

    let craft = |slot| passive_craft_state::Model {
        entity_id: -1,
        owner_entity_id: 2,
        recipe_id: 3,
        building_entity_id: 4,
        timestamp: chrono::DateTime::from_timestamp_micros(123456)
            .unwrap()
            .into(),
        status: 2,
        slot,
        region: 7,
    };
    for slot in [None, Some(0), Some(i64::MAX), None] {
        PASSIVE
            .reconcile(&db, 7, 10, std::iter::once(craft(slot)))
            .await?;
        assert_eq!(
            sqlx::query_scalar::<_, Option<i64>>("SELECT slot FROM passive_craft_state")
                .fetch_one(pool)
                .await?,
            slot
        );
    }
    Ok(())
}
