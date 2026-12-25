//! Mirror current node health, not a hit history. Queue compact columns until
//! reconciliation; subscribers bootstrap from Postgres and receive committed HP.
use super::{
    BroadcastTopics, OutboundWebSocketMessages, SpacetimeUpdateMessages as Msg,
    WorkerReceiveMetrics,
    batched_worker::collect_db_batch_until,
    initial_batches::InitialBatches,
    initial_sync,
    worker_channel::{UnboundedSender, shutdown_channel},
};
use crate::AppState;
use crate::compact::{EntityIds, pack_blocks};
use entity::resource_health_state::{Column, Entity, Model};
use entity::shared::Region;
use game_module::module_bindings::ResourceHealthState;
use sea_orm::{ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter, Statement};
use std::{collections::HashMap, time::Duration};

// Update existing nodes directly instead of hitting an insertion conflict for
// every HP change. Both sources have unique IDs (pending map or validated
// snapshot diff), so each key is written once. The snapshot log needs the
// combined count; rows_affected on the final INSERT would miss the updates.
macro_rules! update_then_insert {
    ($source:literal) => {
        concat!(
            "WITH src(entity_id, region, health) AS (",
            $source,
            "), updated AS (
                UPDATE resource_health_state dst
                SET region = src.region, health = src.health
                FROM src WHERE dst.entity_id = src.entity_id
                RETURNING dst.entity_id
             ), inserted AS (
                INSERT INTO resource_health_state (entity_id, region, health)
                SELECT src.* FROM src LEFT JOIN updated USING (entity_id)
                WHERE updated.entity_id IS NULL
                ON CONFLICT (entity_id) DO UPDATE SET region = EXCLUDED.region, health = EXCLUDED.health
                RETURNING 1
             )
             SELECT (SELECT count(*) FROM updated) + (SELECT count(*) FROM inserted)"
        )
    };
}

mod staged;

const BATCH: usize = 3000;
type Pending = HashMap<i64, Option<Model>>;

pub(super) enum Message {
    Initial(Box<Initial>),
    Upsert {
        entity_id: u64,
        region: Region,
        health: i32,
    },
    Remove(u64),
}

pub(super) struct Initial {
    region: Region,
    blocks: Vec<Block>,
    admission: InitialBatches<ResourceHealthState>,
}

struct Block {
    ids: EntityIds,
    health: crate::compact::Column<u16, i32>,
}

impl Block {
    fn pack(data: Vec<ResourceHealthState>) -> Vec<Self> {
        pack_blocks(data, BATCH, |rows| Self {
            ids: EntityIds::new(rows.iter().map(|row| row.entity_id)),
            health: crate::compact::Column::new(rows.iter().map(|row| row.health)),
        })
    }

    fn into_rows(self, region: Region) -> impl Iterator<Item = Model> + Send {
        self.ids
            .decode()
            .enumerate()
            .map(move |(i, id)| row(region, id, self.health.get(i)))
    }
}

impl From<Msg<ResourceHealthState>> for Message {
    fn from(msg: Msg<ResourceHealthState>) -> Self {
        match msg {
            Msg::Initial {
                database_name: region,
                data,
                batches,
            } => Message::Initial(Box::new(Initial {
                region,
                admission: batches
                    .unwrap_or_else(|| InitialBatches::admitted("resource_health_state", None)),
                blocks: Block::pack(data),
            })),
            Msg::Insert {
                new, database_name, ..
            }
            | Msg::Update {
                new, database_name, ..
            } => Message::Upsert {
                entity_id: new.entity_id,
                region: database_name,
                health: new.health,
            },
            Msg::Remove { delete, .. } => Message::Remove(delete.entity_id),
        }
    }
}

fn upsert(rows: &[Model]) -> Statement {
    let mut ids = Vec::with_capacity(rows.len());
    let mut regions = Vec::with_capacity(rows.len());
    let mut health = Vec::with_capacity(rows.len());
    for row in rows {
        ids.push(row.entity_id);
        regions.push(row.region);
        health.push(row.health);
    }
    // Keep the simple plan for small batches in steady traffic.
    let sql = if rows.len() < 128 {
        "INSERT INTO resource_health_state (entity_id, region, health)
         SELECT * FROM unnest($1::bigint[], $2::smallint[], $3::integer[])
         ON CONFLICT (entity_id) DO UPDATE SET region = EXCLUDED.region, health = EXCLUDED.health"
    } else {
        update_then_insert!("SELECT * FROM unnest($1::bigint[], $2::smallint[], $3::integer[])")
    };
    Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        [ids.into(), regions.into(), health.into()],
    )
}

fn row(region: Region, entity_id: u64, health: i32) -> Model {
    Model {
        entity_id: entity_id as i64,
        region,
        health,
    }
}

fn notify(state: &AppState, id: Option<i64>, health: Option<i32>) {
    let _ = state.tx.send_if_interested(
        BroadcastTopics::new([("resource_health".into(), id)]),
        || OutboundWebSocketMessages::ResourceHealthChanged {
            target_id: id.map(|id| id.to_string()),
            health,
        },
    );
}

async fn flush(state: &AppState, pending: &mut Pending) -> Result<(), DbErr> {
    let mut writes = Vec::with_capacity(pending.len());
    let mut deletes = Vec::new();
    for (id, value) in pending.drain() {
        match value {
            Some(model) => writes.push(model),
            None => deletes.push(id),
        }
    }
    if !writes.is_empty() {
        // The pending hash map scrambles even adjacent IDs in a burst.
        writes.sort_unstable_by_key(|r| r.entity_id);
        state.conn.execute_raw(upsert(&writes)).await?;
        for model in writes {
            notify(state, Some(model.entity_id), Some(model.health));
        }
    }
    if !deletes.is_empty() {
        Entity::delete_many()
            .filter(initial_sync::bigint_keys_filter(Column::EntityId, &deletes))
            .exec(&state.conn)
            .await?;
        for id in deletes {
            notify(state, Some(id), None);
        }
    }
    Ok(())
}

async fn persist(state: &AppState, pending: &mut Pending, message: Message) -> Result<(), DbErr> {
    match message {
        Message::Initial(initial) => {
            let Initial {
                region,
                blocks,
                admission,
            } = *initial;
            // Hold any regional slot until reconciliation and notification finish.
            let _admission = admission.start_processing();
            flush(state, pending).await?;
            staged::reconcile(&state.conn, region, blocks).await?;
            // Reconnect can change or remove a watched node without a live hit.
            notify(state, None, None);
        }
        Message::Upsert {
            entity_id,
            region,
            health,
        } => {
            let model = row(region, entity_id, health);
            pending.insert(model.entity_id, Some(model));
        }
        Message::Remove(id) => {
            pending.insert(id as i64, None);
        }
    }
    Ok(())
}

pub(super) fn start_worker(state: AppState, delay: Duration) -> UnboundedSender<Message> {
    let (tx, mut rx) = shutdown_channel(&state.shutdown);
    state.shutdown.clone().spawn_worker(async move {
        let metrics = WorkerReceiveMetrics::new("resource_health_state");

        let mut batch = Vec::new();
        let mut pending = Pending::new();
        let is_snapshot = |msg: &Message| matches!(msg, Message::Initial(_));
        while collect_db_batch_until(&mut rx, &mut batch, BATCH, delay, is_snapshot).await != 0 {
            metrics.record(batch.len());
            for msg in batch.drain(..) {
                if let Err(error) = persist(&state, &mut pending, msg).await {
                    tracing::error!(%error, "Could not reconcile resource health");
                }
            }
            if let Err(error) = flush(&state, &mut pending).await {
                tracing::error!(%error, "Could not persist resource health");
            }
        }
    });
    tx
}

#[cfg(test)]
#[test]
fn default_snapshot_records_queue_and_processing_time_without_a_slot() {
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    metrics::with_local_recorder(&recorder, || {
        let Message::Initial(initial) = Message::from(Msg::Initial {
            database_name: 7,
            data: Vec::new(),
            batches: None,
        }) else {
            panic!("expected initial snapshot")
        };
        drop(initial.admission.start_processing());
    });
    let metrics = recorder.handle().render();
    for phase in ["queue", "processing"] {
        assert!(metrics.contains(&format!(
            "worker_initial_{phase}_seconds_count{{worker=\"resource_health_state\"}} 1"
        )));
    }
}

#[cfg(test)]
#[test]
fn compact_queue_preserves_order_and_full_width_values_across_blocks() {
    assert!(size_of::<Message>() <= 16);
    assert!(size_of::<Message>() < size_of::<Msg<ResourceHealthState>>());
    assert!(Block::pack(Vec::new()).is_empty());

    // A dense high-ID block, a wide block, and a partial final block.
    let data: Vec<_> = (0..2 * BATCH + 1)
        .map(|i| ResourceHealthState {
            entity_id: if i < BATCH {
                u64::MAX - i as u64
            } else if i == BATCH {
                0
            } else {
                (1_u64 << 48) + i as u64
            },
            health: [i32::MIN, 0, i32::MAX][i % 3],
        })
        .collect();
    let Message::Initial(initial) = Message::from(Msg::Initial {
        database_name: 7,
        data: data.clone(),
        batches: None,
    }) else {
        panic!("expected initial snapshot")
    };
    let Initial { region, blocks, .. } = *initial;
    assert_eq!(region, 7);
    assert_eq!(blocks.len(), 3);
    let bytes = |block: &Block| block.ids.bytes() + block.health.bytes();
    assert_eq!(bytes(&blocks[0]), 8 * BATCH);
    assert_eq!(bytes(&blocks[1]), 12 * BATCH);
    let mut rows = blocks.into_iter().flat_map(|block| block.into_rows(region));
    for expected in data {
        let model = rows.next().unwrap();
        assert_eq!(model.entity_id as u64, expected.entity_id);
        assert_eq!(model.health, expected.health);
        assert_eq!(model.region, 7);
    }
    assert!(rows.next().is_none());
}

#[cfg(test)]
#[test]
fn health_columns_choose_width_independently_for_each_block() {
    let data: Vec<_> = (0..BATCH * 3)
        .map(|i| ResourceHealthState {
            entity_id: i as u64,
            health: match i / BATCH {
                0 => i32::MIN,
                1 => [0, i32::from(u16::MAX)][i % 2],
                _ => [1, i32::from(u16::MAX) + 1][i % 2],
            },
        })
        .collect();
    let blocks = Block::pack(data.clone());
    assert_eq!(blocks[0].health.bytes(), 0);
    assert_eq!(blocks[1].health.bytes(), BATCH * 2);
    assert_eq!(blocks[2].health.bytes(), BATCH * 4);
    let values = blocks.into_iter().flat_map(|b| b.into_rows(1));
    assert!(values.map(|r| r.health).eq(data.iter().map(|r| r.health)));
}

#[cfg(test)]
#[tokio::test]
async fn live_upsert_coalesces_updates_and_notifies_after_flush() -> anyhow::Result<()> {
    use sea_orm::{MockDatabase, MockExecResult, Value};

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            last_insert_id: 0,
            rows_affected: 1,
        }])
        .into_connection();
    let (out, mut events) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(db.clone(), out, Default::default());
    let _watcher = state
        .subscribe_test_client(&[("resource_health", Some(1)), ("resource_health", None)])
        .await;
    let tx = start_worker(state.clone(), Duration::from_secs(1));
    let hp = |entity_id, health| ResourceHealthState { entity_id, health };
    let send = |msg| tx.send(Message::from(msg)).unwrap();
    send(Msg::Insert {
        database_name: 14,
        new: hp(1, 70),
        event: None,
    });
    send(Msg::Update {
        database_name: 8,
        old: hp(1, 70),
        new: hp(1, 42),
        event: None,
    });
    state.shutdown.drain().await;

    let log = db.into_transaction_log();
    assert_eq!(log.len(), 1);
    let live = &log[0].statements()[0];
    assert!(
        live.sql
            .contains("unnest($1::bigint[], $2::smallint[], $3::integer[])")
    );
    assert!(!live.sql.contains("RETURNING"));
    assert_eq!(
        live.values.as_ref().unwrap().0,
        [
            Value::from(vec![1_i64]),
            Value::from(vec![8_i16]),
            Value::from(vec![42_i32])
        ]
    );
    assert!(matches!(
        events.try_recv()?,
        OutboundWebSocketMessages::ResourceHealthChanged { target_id: Some(id), health: Some(42) } if id == "1"
    ));
    assert!(events.try_recv().is_err());
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn failed_live_flush_stops_before_snapshot_and_notification() {
    use sea_orm::MockDatabase;
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_errors([DbErr::Custom("live".into())])
        .into_connection();
    let (out, mut events) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(db.clone(), out, Default::default());
    let _watcher = state
        .subscribe_test_client(&[("resource_health", Some(1)), ("resource_health", None)])
        .await;
    let mut pending = Pending::from([(
        1,
        Some(Model {
            entity_id: 1,
            region: 7,
            health: 42,
        }),
    )]);

    let snapshot = Msg::Initial {
        database_name: 7,
        data: vec![ResourceHealthState {
            entity_id: 2,
            health: 50,
        }],
        batches: None,
    };
    assert_eq!(
        persist(&state, &mut pending, Message::from(snapshot)).await,
        Err(DbErr::Custom("live".into()))
    );
    assert_eq!(db.into_transaction_log().len(), 1);
    assert!(events.try_recv().is_err());
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires RESOURCE_HEALTH_TEST_URL; uses PostgreSQL temporary tables"]
async fn live_burst_updates_moved_nodes_inserts_missing_and_preserves_neighbors()
-> anyhow::Result<()> {
    use sea_orm::{ConnectOptions, Database, QueryOrder};
    let mut opts = ConnectOptions::new(std::env::var("RESOURCE_HEALTH_TEST_URL")?);
    opts.max_connections(1).set_schema_search_path("pg_temp");
    let db = Database::connect(opts).await?;
    db.execute_unprepared(
        "CREATE TEMP TABLE resource_health_state (
            entity_id bigint PRIMARY KEY, region smallint NOT NULL, health integer NOT NULL);
         INSERT INTO resource_health_state SELECT n, 8, 100 FROM generate_series(0, 2999, 2) n;
         INSERT INTO resource_health_state VALUES (9223372036854775807, 9, 10)",
    )
    .await?;
    let (out, _events) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(db.clone(), out, Default::default());
    let mut pending = Pending::new();
    let mut expected = vec![row(9, i64::MAX as u64, 10)];
    for i in 0..BATCH as u64 {
        let entity_id = if i == 1 { u64::MAX } else { i };
        let last = [i32::MIN, 0, i32::MAX][i as usize % 3];
        if i != 2 {
            expected.push(row(7, entity_id, last));
        }
        for health in [50, last] {
            persist(
                &state,
                &mut pending,
                Message::Upsert {
                    entity_id,
                    region: 7,
                    health,
                },
            )
            .await?;
        }
    }
    persist(&state, &mut pending, Message::Remove(2)).await?;
    expected.sort_unstable_by_key(|r| r.entity_id);
    flush(&state, &mut pending).await?;
    assert!(pending.is_empty());
    assert_eq!(
        Entity::find()
            .order_by_asc(Column::EntityId)
            .all(&db)
            .await?,
        expected
    );
    Ok(())
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires RESOURCE_HEALTH_TEST_URL; uses PostgreSQL temporary tables"]
async fn mirrors_health_and_reconciles_despawned_nodes() -> anyhow::Result<()> {
    use migration::{Migrator, MigratorTrait, SchemaManager};
    use sea_orm::{ConnectOptions, Database, QueryOrder};
    let mut opts = ConnectOptions::new(std::env::var("RESOURCE_HEALTH_TEST_URL")?);
    opts.max_connections(1).set_schema_search_path("pg_temp");
    let db = Database::connect(opts).await?;
    db.execute_unprepared("CREATE TEMP TABLE resource_desc (id integer PRIMARY KEY)")
        .await?;
    let schema = SchemaManager::new(&db);
    let migration = Migrator::migrations()
        .into_iter()
        .find(|m| m.name() == "m20261124_000004_resource_health")
        .unwrap();
    migration.up(&schema).await?;
    db.execute_unprepared("INSERT INTO resource_health_state VALUES (1,14,60), (2,7,100)")
        .await?;
    let (out, mut events) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(db.clone(), out, Default::default());
    const ID: u64 = 9007199254740993;
    let _watcher = state
        .subscribe_test_client(&[
            ("resource_health", Some(ID as i64)),
            ("resource_health", Some(3)),
            ("resource_health", None),
        ])
        .await;
    let tx = start_worker(state.clone(), Duration::from_millis(1));
    let hp = |health| ResourceHealthState {
        entity_id: ID,
        health,
    };
    let snapshot = |region, data| Msg::Initial {
        database_name: region,
        data,
        batches: None,
    };
    let other = |health| ResourceHealthState {
        entity_id: 3,
        health,
    };
    let send = |msg| tx.send(Message::from(msg)).unwrap();
    send(snapshot(14, vec![hp(100), other(20)]));
    send(Msg::Update {
        database_name: 14,
        old: hp(100),
        new: hp(42),
        event: None,
    });
    send(Msg::Update {
        database_name: 8,
        old: other(20),
        new: other(70_000),
        event: None,
    });
    // A snapshot is an ordering boundary for pending live updates.
    send(snapshot(
        7,
        vec![ResourceHealthState {
            entity_id: 2,
            health: 101,
        }],
    ));
    send(Msg::Remove {
        database_name: 14,
        delete: hp(42),
        event: None,
    });
    state.shutdown.drain().await;
    // Coalesced live writes may flush in either order. Both must be
    // published between the two committed snapshot invalidations.
    let mut live = Vec::new();
    for index in 0..5 {
        let OutboundWebSocketMessages::ResourceHealthChanged { target_id, health } =
            events.try_recv()?
        else {
            panic!("expected a targeted HP update");
        };
        match index {
            0 | 3 => assert_eq!((target_id, health), (None, None)),
            1 | 2 => live.push((target_id.unwrap().parse::<u64>()?, health)),
            _ => assert_eq!((target_id, health), (Some(ID.to_string()), None)),
        }
    }
    live.sort_unstable();
    assert_eq!(live, [(3, Some(70_000)), (ID, Some(42))]);
    assert!(events.try_recv().is_err());
    assert_eq!(
        Entity::find()
            .order_by_asc(Column::EntityId)
            .all(&db)
            .await?,
        vec![
            Model {
                entity_id: 2,
                region: 7,
                health: 101
            },
            Model {
                entity_id: 3,
                region: 8,
                health: 70_000
            }
        ]
    );
    migration.down(&schema).await?;
    Ok(())
}
