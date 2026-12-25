use crate::AppState;
use crate::websocket::SpacetimeUpdateMessages;
use crate::websocket::batched_worker::BatchedWorker;
use crate::websocket::worker_channel::{UnboundedReceiver, UnboundedSender};
use entity::shared::Region;
use foldhash::{HashMap, HashMapExt};
use game_module::module_bindings::LocationState;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use snapshot::Snapshot;
use std::collections::hash_map::Entry;
use std::time::Duration;
use tokio::sync::mpsc::Sender;

mod snapshot;
mod typed;

pub(crate) enum Message {
    Initial(Snapshot, Region),
    Insert(LocationState, Region),
    Update(LocationState, Region),
    Remove(LocationState, Region),
}

impl From<SpacetimeUpdateMessages<LocationState>> for Message {
    fn from(msg: SpacetimeUpdateMessages<LocationState>) -> Self {
        match msg {
            SpacetimeUpdateMessages::Initial {
                data,
                database_name,
                ..
            } => Message::Initial(Snapshot::new(data), database_name),
            SpacetimeUpdateMessages::Insert {
                new, database_name, ..
            } => Message::Insert(new, database_name),
            SpacetimeUpdateMessages::Update {
                new, database_name, ..
            } => Message::Update(new, database_name),
            SpacetimeUpdateMessages::Remove {
                delete,
                database_name,
                ..
            } => Message::Remove(delete, database_name),
        }
    }
}

// Backpressure the row-to-database-model expansion while PostgreSQL catches up.
// Each operation is at most one worker batch, rather than a full snapshot.
const LOCATION_DB_QUEUE_CAPACITY: usize = 2;

#[derive(Clone, Copy)]
enum WriteSource {
    Snapshot,
    Live,
}

// Keep the SDK widths in the queue. Widening x, z and dimension to the
// database's bigint columns here costs another 16 bytes per pending row.
#[derive(Clone, Debug, PartialEq)]
struct PendingLocation {
    entity_id: i64,
    chunk_index: i64,
    x: i32,
    z: i32,
    dimension: u32,
    region: Region,
}

impl PendingLocation {
    fn new(row: LocationState, region: Region) -> Self {
        Self {
            entity_id: row.entity_id as i64,
            chunk_index: row.chunk_index as i64,
            x: row.x,
            z: row.z,
            dimension: row.dimension,
            region,
        }
    }
}

enum LocationStateDbOperation {
    Upsert(Vec<PendingLocation>, WriteSource),
    Delete(Vec<i64>),
}

impl LocationStateDbOperation {
    fn kind_and_rows(&self) -> (&'static str, usize) {
        match self {
            Self::Upsert(rows, _) => ("upsert", rows.len()),
            Self::Delete(rows) => ("delete", rows.len()),
        }
    }
}

// Remains accurate even if forced shutdown cancels the database future.
struct InFlightLocationDbOperation {
    operations: metrics::Gauge,
    rows: metrics::Gauge,
    count: f64,
}

impl InFlightLocationDbOperation {
    fn new(kind: &'static str, count: usize) -> Self {
        let operations = metrics::gauge!("location_db_in_flight_operations", "operation" => kind);
        let rows = metrics::gauge!("location_db_in_flight_rows", "operation" => kind);
        operations.increment(1.0);
        rows.increment(count as f64);
        Self {
            operations,
            rows,
            count: count as f64,
        }
    }
}

impl Drop for InFlightLocationDbOperation {
    fn drop(&mut self) {
        self.operations.decrement(1.0);
        self.rows.decrement(self.count);
    }
}

pub(crate) struct LocationStateWorker {
    rx: UnboundedReceiver<Message>,
    tx: UnboundedSender<Message>,
    batch_size: usize,
    time_limit: Duration,
    db_tx: Sender<LocationStateDbOperation>,
    messages: Vec<PendingLocation>,
    message_positions: HashMap<i64, usize>,
    messages_delete: Vec<i64>,
    delete_positions: HashMap<i64, usize>,
}

impl LocationStateWorker {
    pub(crate) fn new(global_app_state: AppState, batch_size: usize, time_limit: Duration) -> Self {
        let db_tx = start_location_state_db_worker(global_app_state.clone());
        let (tx, rx) =
            crate::websocket::worker_channel::shutdown_channel(&global_app_state.shutdown);

        Self {
            rx,
            tx,
            batch_size,
            time_limit,
            db_tx,
            messages: Vec::new(),
            message_positions: HashMap::new(),
            messages_delete: Vec::new(),
            delete_positions: HashMap::new(),
        }
    }

    async fn queue_upserts(&self, messages: Vec<PendingLocation>, source: WriteSource) {
        if messages.is_empty() {
            return;
        }

        let count = messages.len();
        if let Err(error) = self
            .db_tx
            .send(LocationStateDbOperation::Upsert(messages, source))
            .await
        {
            tracing::error!(
                error = error.to_string(),
                "Could not queue LocationState upserts"
            );
        } else {
            metrics::counter!("location_db_queued_operations_total", "operation" => "upsert")
                .increment(1);
            metrics::counter!("location_db_queued_rows_total", "operation" => "upsert")
                .increment(count as u64);
        }
    }

    async fn queue_deletes(&self, ids: Vec<i64>) {
        if ids.is_empty() {
            return;
        }

        let count = ids.len();
        if let Err(error) = self.db_tx.send(LocationStateDbOperation::Delete(ids)).await {
            tracing::error!(
                error = error.to_string(),
                "Could not queue LocationState deletes"
            );
        } else {
            metrics::counter!("location_db_queued_operations_total", "operation" => "delete")
                .increment(1);
            metrics::counter!("location_db_queued_rows_total", "operation" => "delete")
                .increment(count as u64);
        }
    }

    #[cfg(test)]
    async fn handle_initial(&mut self, data: Vec<LocationState>, database_name: Region) {
        self.handle_message(Message::from(SpacetimeUpdateMessages::Initial {
            data,
            database_name,
            batches: None,
        }))
        .await;
    }

    fn snapshot_limit(&self) -> usize {
        self.batch_size.saturating_mul(50).min(150_000)
    }

    async fn handle_initial_rows(
        &mut self,
        data: impl Iterator<Item = LocationState> + Send,
        total: usize,
        database_name: Region,
    ) {
        // Each initial subscription covers only one chunk, not the whole region.
        // Upsert all received rows (including new entities), but never interpret
        // absent entities as deletions from other chunks. Live deletes still apply.
        let limit = self.snapshot_limit();
        // A 150k batch would otherwise grow to 262,144 slots, retained by
        // each queued write. Duplicates may reduce the actual row count.
        let reserve = total.min(limit.saturating_sub(self.messages.len()));
        self.messages.reserve_exact(reserve);
        self.message_positions.reserve(reserve);
        for (i, location) in data.enumerate() {
            self.handle_insert(location, database_name).await;
            if self.messages.len() >= limit {
                self.flush_messages(WriteSource::Snapshot).await;
                self.messages
                    .reserve_exact(total.saturating_sub(i + 1).min(limit));
            }
        }
        self.flush_messages(WriteSource::Snapshot).await;
        // The much smaller live batches shouldn't pin a snapshot-sized map.
        if self.message_positions.capacity() > self.batch_size.saturating_mul(2) {
            self.message_positions = HashMap::new();
        }
    }

    async fn handle_insert(&mut self, new: LocationState, database_name: Region) {
        let model = PendingLocation::new(new, database_name);

        // The conflict key is entity_id alone, including across regions. A later
        // operation supersedes every pending write/delete for this entity.
        // Index the batch so initial snapshots do not scan all preceding rows
        // for every insert. Ordering between different entity IDs is immaterial.
        let id = model.entity_id;
        if let Some(index) = self.delete_positions.remove(&id) {
            self.messages_delete.swap_remove(index);
            if let Some(&moved_id) = self.messages_delete.get(index) {
                self.delete_positions.insert(moved_id, index);
            }
        }
        match self.message_positions.entry(id) {
            Entry::Occupied(slot) => self.messages[*slot.get()] = model,
            Entry::Vacant(slot) => {
                slot.insert(self.messages.len());
                self.messages.push(model);
            }
        }
    }

    async fn handle_update(&mut self, new: LocationState, database_name: Region) {
        // PostgreSQL rejects duplicate conflict keys within one INSERT statement.
        // Updates must coalesce exactly like inserts and initial chunk rows.
        self.handle_insert(new, database_name).await;
    }

    async fn handle_remove(&mut self, delete: LocationState, _database_name: Region) {
        let id = delete.entity_id as i64;

        if let Some(index) = self.message_positions.remove(&id) {
            self.messages.swap_remove(index);
            if let Some(moved) = self.messages.get(index) {
                self.message_positions.insert(moved.entity_id, index);
            }
        }
        if let Entry::Vacant(slot) = self.delete_positions.entry(id) {
            slot.insert(self.messages_delete.len());
            self.messages_delete.push(id);
        }
    }

    async fn flush_messages(&mut self, source: WriteSource) {
        if self.messages.is_empty() {
            return;
        }

        let messages = std::mem::take(&mut self.messages);
        self.message_positions.clear();
        self.queue_upserts(messages, source).await;
    }

    async fn flush_deletes(&mut self) {
        if self.messages_delete.is_empty() {
            return;
        }

        tracing::debug!("LocationState::Remove");
        let messages_delete = std::mem::take(&mut self.messages_delete);
        self.delete_positions.clear();
        self.queue_deletes(messages_delete).await;
    }
}

impl BatchedWorker for LocationStateWorker {
    type Message = Message;

    fn rx(&mut self) -> &mut UnboundedReceiver<Self::Message> {
        &mut self.rx
    }

    fn tx(&self) -> UnboundedSender<Self::Message> {
        self.tx.clone()
    }

    fn worker_name(&self) -> &'static str {
        "location_state"
    }

    fn batch_delay(&self) -> Duration {
        self.time_limit
    }

    fn should_flush(&self) -> bool {
        self.messages.len() >= self.batch_size || self.messages_delete.len() >= self.batch_size
    }

    fn is_idle(&self) -> bool {
        self.messages.is_empty() && self.messages_delete.is_empty()
    }

    fn reset_batch(&mut self) {}

    async fn handle_message(&mut self, msg: Self::Message) {
        match msg {
            Message::Initial(snapshot, region) => {
                let count = snapshot.len();
                self.handle_initial_rows(snapshot.into_rows(), count, region)
                    .await;
            }
            Message::Insert(new, region) => self.handle_insert(new, region).await,
            Message::Update(new, region) => self.handle_update(new, region).await,
            Message::Remove(delete, region) => self.handle_remove(delete, region).await,
        }
    }

    async fn flush(&mut self) {
        self.flush_messages(WriteSource::Live).await;
        self.flush_deletes().await;
    }
}

fn start_location_state_db_worker(global_app_state: AppState) -> Sender<LocationStateDbOperation> {
    let (tx, mut rx) =
        tokio::sync::mpsc::channel::<LocationStateDbOperation>(LOCATION_DB_QUEUE_CAPACITY);
    global_app_state.shutdown.clone().spawn_worker(async move {
        while let Some(operation) = rx.recv().await {
            let (kind, count) = operation.kind_and_rows();
            metrics::counter!("location_db_received_operations_total", "operation" => kind)
                .increment(1);
            metrics::counter!("location_db_received_rows_total", "operation" => kind)
                .increment(count as u64);
            let _in_flight = InFlightLocationDbOperation::new(kind, count);
            match operation {
                LocationStateDbOperation::Upsert(messages, source) => {
                    insert_multiple_location_state(&global_app_state, messages, source).await;
                }
                LocationStateDbOperation::Delete(ids) => {
                    delete_multiple_location_state(&global_app_state, ids).await;
                }
            }
        }
    });

    tx
}

async fn delete_multiple_location_state(global_app_state: &AppState, ids: Vec<i64>) {
    for chunk_ids in ids.chunks(1000) {
        let chunk_ids = chunk_ids.to_vec();
        if let Err(error) = ::entity::location_state::Entity::delete_many()
            .filter(::entity::location_state::Column::EntityId.is_in(chunk_ids.clone()))
            .exec(&global_app_state.conn)
            .await
        {
            let chunk_ids_str: Vec<String> = chunk_ids.iter().map(|id| id.to_string()).collect();
            tracing::error!(
                LocationState = chunk_ids_str.join(","),
                error = error.to_string(),
                "Could not delete LocationState"
            );
        }
    }
}

async fn insert_multiple_location_state(
    global_app_state: &AppState,
    messages: Vec<PendingLocation>,
    source: WriteSource,
) {
    let count = messages.len() as u64;
    let pool = global_app_state.conn.get_postgres_connection_pool();
    match typed::write(pool, messages, source).await {
        Ok(written) => {
            metrics::counter!("location_db_unchanged_rows_total").increment(count - written)
        }
        Err(err) => tracing::error!(%err, "Error inserting LocationState"),
    }
}

#[cfg(test)]
#[path = "../../benches/location-snapshot/replay.rs"]
mod replay;

#[cfg(test)]
mod tests {
    use super::*;

    // Run explicitly with FIXED_SHAPE_TEST_DATABASE_URL; all writes are to
    // transaction-local temporary tables, and the transaction is rolled back.
    #[tokio::test]
    #[ignore = "requires PostgreSQL and FIXED_SHAPE_TEST_DATABASE_URL"]
    async fn generated_fixed_shape_statements_execute_on_postgres() {
        use sea_orm::{
            ConnectionTrait, Database, DbBackend, QuerySelect, Statement, TransactionTrait,
        };
        let url = std::env::var("FIXED_SHAPE_TEST_DATABASE_URL").unwrap();
        let db = Database::connect(url).await.unwrap();
        let tx = db.begin().await.unwrap();
        tx.execute_raw(Statement::from_string(DbBackend::Postgres,
            "CREATE TEMP TABLE building_state (entity_id bigint PRIMARY KEY, region smallint NOT NULL) ON COMMIT DROP".to_owned())).await.unwrap();
        tx.execute_raw(Statement::from_string(
            DbBackend::Postgres,
            "INSERT INTO building_state VALUES (1, 3), (2, 3), (3, 4)".to_owned(),
        ))
        .await
        .unwrap();
        let ids = entity::building_state::Entity::find()
            .select_only()
            .column(entity::building_state::Column::EntityId)
            .filter(entity::building_state::Column::Region.eq(3_i16))
            .filter(crate::websocket::initial_sync::bigint_keys_filter(
                entity::building_state::Column::EntityId,
                &[2, 3],
            ))
            .into_tuple::<i64>()
            .all(&tx)
            .await
            .unwrap();
        assert_eq!(ids, [2]);
        tx.rollback().await.unwrap();
    }

    #[test]
    fn database_queue_and_in_flight_metrics_count_operations_and_rows() {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            let (worker, mut operations) = worker();
            futures::executor::block_on(
                worker.queue_upserts(vec![model(1, 1, 1), model(2, 2, 1)], WriteSource::Live),
            );
            futures::executor::block_on(worker.queue_deletes(vec![3]));
            let first = operations.try_recv().unwrap();
            let (kind, count) = first.kind_and_rows();
            let guard = InFlightLocationDbOperation::new(kind, count);
            let rendered = handle.render();
            assert!(
                rendered.contains("location_db_queued_operations_total{operation=\"upsert\"} 1")
            );
            assert!(rendered.contains("location_db_queued_rows_total{operation=\"upsert\"} 2"));
            assert!(rendered.contains("location_db_queued_rows_total{operation=\"delete\"} 1"));
            assert!(rendered.contains("location_db_in_flight_rows{operation=\"upsert\"} 2"));
            drop(guard);
            assert!(
                handle
                    .render()
                    .contains("location_db_in_flight_rows{operation=\"upsert\"} 0")
            );
        });
    }

    fn location(entity_id: u64, x: i32) -> LocationState {
        LocationState {
            entity_id,
            chunk_index: 3003,
            x,
            z: 10,
            dimension: 1,
        }
    }

    pub(super) fn model(entity_id: u64, x: i32, region: Region) -> PendingLocation {
        PendingLocation::new(location(entity_id, x), region)
    }

    pub(super) fn worker() -> (
        LocationStateWorker,
        tokio::sync::mpsc::Receiver<LocationStateDbOperation>,
    ) {
        let (tx, rx) = crate::websocket::worker_channel::unbounded_channel();
        let (db_tx, db_rx) = tokio::sync::mpsc::channel(LOCATION_DB_QUEUE_CAPACITY);
        (
            LocationStateWorker {
                tx,
                rx,
                db_tx,
                batch_size: 10,
                time_limit: Duration::from_millis(200),
                messages: Vec::new(),
                message_positions: HashMap::new(),
                messages_delete: Vec::new(),
                delete_positions: HashMap::new(),
            },
            db_rx,
        )
    }

    #[tokio::test]
    async fn repeated_updates_write_only_latest_row_per_conflict_key() {
        let (mut worker, mut operations) = worker();
        worker.handle_insert(location(1, 10), 1).await;
        worker.handle_insert(location(2, 20), 1).await;
        worker.handle_update(location(1, 30), 1).await;
        worker.handle_update(location(1, 40), 2).await;
        worker.handle_update(location(1, 50), 3).await;
        assert_eq!(worker.messages, [model(1, 50, 3), model(2, 20, 1)]);
        worker.flush().await;
        let LocationStateDbOperation::Upsert(rows, WriteSource::Live) =
            operations.try_recv().unwrap()
        else {
            panic!("expected upsert");
        };
        assert!(operations.try_recv().is_err());
        assert_eq!(rows, [model(1, 50, 3), model(2, 20, 1)]);
    }

    #[test]
    fn location_upsert_uses_fixed_shape_and_paired_arrays() {
        use sea_orm::sqlx::{Arguments, Execute};
        for source in [WriteSource::Live, WriteSource::Snapshot] {
            let one = typed::bind(&[model(1, 10, 1)], source);
            let mut many = typed::bind(&[model(1, 10, 1), model(2, 20, 3)], source);
            assert_eq!(many.take_arguments().unwrap().unwrap().len(), 6);
            assert_eq!(one.sql(), many.sql());
        }
    }

    #[tokio::test]
    async fn later_deletes_and_upserts_cancel_all_prior_operations_for_entity() {
        let (mut worker, mut operations) = worker();
        worker.handle_insert(location(1, 10), 1).await;
        worker.handle_insert(location(2, 20), 1).await;
        worker.handle_insert(location(1, 30), 2).await;
        worker.handle_remove(location(1, 30), 2).await;
        worker.handle_remove(location(1, 30), 2).await;
        assert_eq!(worker.messages, [model(2, 20, 1)]);
        assert_eq!(worker.messages_delete, [1]);
        worker.handle_update(location(1, 40), 3).await;
        assert!(worker.messages_delete.is_empty());
        assert_eq!(worker.messages, [model(2, 20, 1), model(1, 40, 3)]);
        worker.handle_remove(location(1, 40), 3).await;
        worker.flush().await;
        assert!(
            matches!(operations.try_recv().unwrap(), LocationStateDbOperation::Upsert(rows, _) if rows == [model(2, 20, 1)])
        );
        assert!(
            matches!(operations.try_recv().unwrap(), LocationStateDbOperation::Delete(ids) if ids == [1])
        );
        assert!(worker.is_idle());
    }

    #[tokio::test]
    async fn mixed_operations_match_latest_entity_state_across_batch_reuse() {
        use std::collections::{BTreeMap, HashSet};

        let (mut worker, mut operations) = worker();
        let mut expected = BTreeMap::new();
        let mut random = 17_u64;
        for step in 0..1_000 {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
            let id = (random >> 32) % 31;
            let region = (step % 9 + 1) as Region;
            if random.is_multiple_of(3) {
                worker.handle_remove(location(id, step), region).await;
                expected.insert(id as i64, None);
            } else {
                worker.handle_update(location(id, step), region).await;
                expected.insert(id as i64, Some(model(id, step, region)));
            }

            if step % 37 == 0 || step == 999 {
                worker.flush().await;
                let mut actual = BTreeMap::new();
                let mut seen = HashSet::new();
                while let Ok(operation) = operations.try_recv() {
                    match operation {
                        LocationStateDbOperation::Upsert(rows, _) => {
                            for row in rows {
                                let id = row.entity_id;
                                assert!(seen.insert(id), "duplicate conflict key {id}");
                                actual.insert(id, Some(row));
                            }
                        }
                        LocationStateDbOperation::Delete(ids) => {
                            for id in ids {
                                assert!(seen.insert(id), "conflicting pending operation {id}");
                                actual.insert(id, None);
                            }
                        }
                    }
                }
                assert_eq!(actual, expected);
                expected.clear();
                assert!(worker.is_idle());
            }
        }
    }

    #[tokio::test]
    async fn compact_queue_drains_live_and_snapshot_rows_in_order_on_shutdown() {
        let shutdown = crate::shutdown::Shutdown::default();
        let (mut worker, mut operations) = worker();
        (worker.tx, worker.rx) = crate::websocket::worker_channel::shutdown_channel(&shutdown);
        worker.time_limit = Duration::from_secs(60);
        let tx = worker.tx();
        let send = |msg| tx.send(Message::from(msg)).unwrap();
        send(SpacetimeUpdateMessages::Insert {
            event: None,
            new: location(1, 10),
            database_name: 1,
        });
        send(SpacetimeUpdateMessages::Remove {
            event: None,
            delete: location(u64::MAX, 10),
            database_name: 1,
        });
        // The last duplicate is in a new storage block. It must replace the
        // previous row without a flush, and cancel the pending live delete.
        let mut data = vec![location(u64::MAX, 20); snapshot::BLOCK_ROWS];
        data.push(location(u64::MAX, i32::MIN));
        send(SpacetimeUpdateMessages::Initial {
            data,
            database_name: 2,
            batches: None,
        });
        send(SpacetimeUpdateMessages::Update {
            event: None,
            old: location(1, 10),
            new: location(1, i32::MAX),
            database_name: 3,
        });
        send(SpacetimeUpdateMessages::Remove {
            event: None,
            delete: location(u64::MAX, i32::MIN),
            database_name: 2,
        });
        worker.start(&shutdown);
        let drain = tokio::spawn(async move { shutdown.drain().await });
        let Some(LocationStateDbOperation::Upsert(initial, WriteSource::Snapshot)) =
            operations.recv().await
        else {
            panic!("expected snapshot flush");
        };
        assert_eq!(initial, [model(1, 10, 1), model(u64::MAX, i32::MIN, 2)]);
        let Some(LocationStateDbOperation::Upsert(live, WriteSource::Live)) =
            operations.recv().await
        else {
            panic!("expected live upsert on shutdown");
        };
        assert_eq!(live, [model(1, i32::MAX, 3)]);
        assert!(matches!(
            operations.recv().await,
            Some(LocationStateDbOperation::Delete(ids)) if ids == [u64::MAX as i64]
        ));
        tokio::time::timeout(Duration::from_secs(2), drain)
            .await
            .unwrap()
            .unwrap();
        assert!(operations.recv().await.is_none());
    }

    #[tokio::test]
    async fn initial_chunk_duplicates_and_live_updates_remain_ordered_across_flushes() {
        let (mut worker, mut operations) = worker();
        worker.handle_update(location(1, 10), 1).await;
        worker
            .handle_initial(vec![location(1, 20), location(1, 30)], 2)
            .await;
        assert!(
            matches!(operations.try_recv().unwrap(), LocationStateDbOperation::Upsert(rows, _) if rows == [model(1, 30, 2)])
        );
        worker.handle_update(location(1, 40), 2).await;
        worker.handle_update(location(1, 50), 2).await;
        worker.flush().await;
        assert!(
            matches!(operations.try_recv().unwrap(), LocationStateDbOperation::Upsert(rows, _) if rows == [model(1, 50, 2)])
        );
        worker.handle_initial(vec![], 2).await;
        assert!(
            operations.try_recv().is_err(),
            "empty chunk snapshots never imply stale deletion"
        );
    }

    #[tokio::test]
    async fn snapshot_sizes_the_last_batch_and_releases_the_large_lookup_table() {
        assert!(size_of::<PendingLocation>() <= 32);
        let (mut worker, mut operations) = worker();
        let limit = worker.snapshot_limit();
        let count = limit + 11;
        worker
            .handle_initial((0..count as u64).map(|id| location(id, 10)).collect(), 1)
            .await;
        for expected in [limit, 11] {
            let LocationStateDbOperation::Upsert(rows, WriteSource::Snapshot) =
                operations.try_recv().unwrap()
            else {
                panic!("expected a snapshot upsert");
            };
            assert_eq!(rows.len(), expected);
            assert_eq!(rows.capacity(), expected);
        }
        assert_eq!(worker.message_positions.capacity(), 0);
        worker.handle_update(location(10, -1), 2).await;
        assert_eq!(worker.messages, [model(10, -1, 2)]);
    }

    #[tokio::test]
    async fn initial_expansion_waits_for_database_capacity_and_preserves_every_row() {
        let (mut worker, mut operations) = worker();
        worker.batch_size = 2;
        let batches = LOCATION_DB_QUEUE_CAPACITY + 3;
        let limit = worker.snapshot_limit();
        let count = batches * limit;
        let initial =
            worker.handle_initial((0..count as u64).map(|id| location(id, 10)).collect(), 1);
        tokio::pin!(initial);
        assert!(futures::poll!(initial.as_mut()).is_pending());
        assert_eq!(operations.len(), LOCATION_DB_QUEUE_CAPACITY);

        let (_, ids) = tokio::join!(initial, async {
            let mut ids = Vec::new();
            for _ in 0..batches {
                let LocationStateDbOperation::Upsert(rows, _) = operations.recv().await.unwrap()
                else {
                    panic!("expected an upsert batch");
                };
                assert_eq!(rows.len(), limit);
                ids.extend(rows.iter().map(|row| row.entity_id));
            }
            ids
        });
        assert_eq!(ids, (0..count as i64).collect::<Vec<_>>());
        assert!(operations.is_empty());
    }

    #[tokio::test]
    async fn closed_database_queue_releases_a_blocked_snapshot_producer() {
        let (mut worker, operations) = worker();
        worker.batch_size = 1;
        let initial = worker.handle_initial(
            (0..((LOCATION_DB_QUEUE_CAPACITY + 2) * worker.snapshot_limit()) as u64)
                .map(|id| location(id, 10))
                .collect(),
            1,
        );
        tokio::pin!(initial);
        assert!(futures::poll!(initial.as_mut()).is_pending());
        drop(operations);
        tokio::time::timeout(Duration::from_secs(1), initial)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn chunk_snapshots_upsert_new_entities_without_deleting_other_chunks() {
        let (tx, rx) = crate::websocket::worker_channel::unbounded_channel();
        let (db_tx, mut db_rx) = tokio::sync::mpsc::channel(LOCATION_DB_QUEUE_CAPACITY);
        let mut worker = LocationStateWorker {
            tx,
            rx,
            db_tx,
            batch_size: 10,
            time_limit: Duration::from_millis(200),
            messages: Vec::new(),
            message_positions: HashMap::new(),
            messages_delete: Vec::new(),
            delete_positions: HashMap::new(),
        };
        for (entity_id, chunk_index) in [(42, 3003), (43, 4003)] {
            worker
                .handle_initial(
                    vec![LocationState {
                        entity_id,
                        chunk_index,
                        x: 0,
                        z: 0,
                        dimension: 1,
                    }],
                    1,
                )
                .await;
            let Some(LocationStateDbOperation::Upsert(rows, _)) = db_rx.recv().await else {
                panic!("chunk snapshot must enqueue an upsert, not a delete");
            };
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].entity_id, entity_id as i64);
        }
        worker.handle_initial(Vec::new(), 1).await;
        assert!(db_rx.try_recv().is_err());
        assert!(worker.messages_delete.is_empty());
    }
}
