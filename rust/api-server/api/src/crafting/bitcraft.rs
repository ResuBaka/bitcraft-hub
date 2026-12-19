use crate::AppState;
use crate::websocket::snapshot_write::{self, Writer};
use crate::websocket::batched_worker::BatchTimer;
use crate::websocket::worker_channel::UnboundedReceiver;
use crate::websocket::{SpacetimeUpdateMessages, WorkerReceiveMetrics};
use game_module::module_bindings::ProgressiveActionState;
use sea_orm::QueryFilter;
use sea_orm::{ColumnTrait, EntityTrait, sea_query};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

fn progress_only(old: &ProgressiveActionState, new: &ProgressiveActionState) -> bool {
    old.entity_id == new.entity_id && old.building_entity_id == new.building_entity_id
        && old.owner_entity_id == new.owner_entity_id && old.recipe_id == new.recipe_id
        && old.craft_count == new.craft_count && old.function_type == new.function_type
}

pub(crate) fn start_worker_progressive_action_state(
    global_app_state: AppState,
    mut rx: UnboundedReceiver<SpacetimeUpdateMessages<ProgressiveActionState>>,
    batch_size: usize,
    time_limit: Duration,
) {
    global_app_state.shutdown.clone().spawn_worker(async move {
        let receive_metrics = WorkerReceiveMetrics::new("progressive_action_state");
        let on_conflict = live_upsert_conflict();

        let mut pending = PendingActions::default();
        const RECEIVE_LIMIT: usize = 64;
        let mut ready = Vec::new();
        let mut timer = BatchTimer::new(time_limit);
        loop {
            let count = tokio::select! {
                biased;
                _ = timer.elapsed() => {
                    pending.flush_and_notify(&global_app_state, &on_conflict).await;
                    timer = BatchTimer::new(time_limit);
                    continue;
                }
                count = rx.recv_many(&mut ready, RECEIVE_LIMIT) => count,
            };
            if count == 0 {
                pending
                    .flush_and_notify(&global_app_state, &on_conflict)
                    .await;
                break;
            }
            receive_metrics.record(count);
            for (index, msg) in ready.drain(..).enumerate() {
                timer.start();
                match msg {
                    SpacetimeUpdateMessages::Initial {
                        data,
                        database_name,
                        ..
                    } => {
                        pending
                            .reconcile_snapshot(
                                &global_app_state,
                                &on_conflict,
                                data,
                                database_name,
                                batch_size,
                            )
                            .await;
                        pending.clear_notifications();
                        crate::crafting::notifications::all(&global_app_state);
                    }
                    SpacetimeUpdateMessages::Update {
                        old,
                        new,
                        database_name,
                        ..
                    } => {
                        if progress_only(&old, &new) {
                            pending
                                .progress_updates
                                .insert(new.entity_id as i64, new.clone());
                        } else {
                            pending
                                .changed_buildings
                                .insert(old.building_entity_id as i64);
                            pending
                                .changed_buildings
                                .insert(new.building_entity_id as i64);
                            pending.changed_players.insert(old.owner_entity_id as i64);
                            pending.changed_players.insert(new.owner_entity_id as i64);
                            pending.progress_updates.remove(&(new.entity_id as i64));
                        }
                        let model = ::entity::progressive_action_state::ModelBuilder::new(new)
                            .with_region(database_name)
                            .build();
                        pending.upsert(model);
                    }
                    SpacetimeUpdateMessages::Insert {
                        new, database_name, ..
                    } => {
                        pending
                            .changed_buildings
                            .insert(new.building_entity_id as i64);
                        pending.changed_players.insert(new.owner_entity_id as i64);
                        let model = ::entity::progressive_action_state::ModelBuilder::new(new)
                            .with_region(database_name)
                            .build();
                        pending.upsert(model);
                    }
                    SpacetimeUpdateMessages::Remove { delete, .. } => {
                        pending
                            .changed_buildings
                            .insert(delete.building_entity_id as i64);
                        pending
                            .changed_players
                            .insert(delete.owner_entity_id as i64);
                        pending.progress_updates.remove(&(delete.entity_id as i64));
                        pending.delete(delete.entity_id as i64);
                    }
                }
                // A receive can span several DB flush windows. Finish each one
                // before processing the next FIFO message, even during shutdown.
                // The outer select checks the deadline after the last message.
                if pending.upserts.len() >= batch_size
                    || pending.deletes.len() >= batch_size
                    || (index + 1 < count && timer.is_due())
                {
                    pending
                        .flush_and_notify(&global_app_state, &on_conflict)
                        .await;
                    timer = BatchTimer::new(time_limit);
                }
            }
        }
    });
}

// Keep only the two tiny VALUES shapes. Variable timer batches otherwise
// accumulate separate prepared statements (and type vectors) on every connection.
const LIVE_UNNEST_MIN_ROWS: usize = 3;

#[derive(Default)]
struct PendingActions {
    upserts: HashMap<i64, ::entity::progressive_action_state::Model>,
    deletes: HashSet<i64>,
    rows: Vec<::entity::progressive_action_state::Model>,
    delete_ids: Vec<i64>,
    changed_buildings: HashSet<i64>,
    changed_players: HashSet<i64>,
    progress_updates: HashMap<i64, ProgressiveActionState>,
}

impl PendingActions {
    fn clear_notifications(&mut self) {
        self.changed_buildings.clear();
        self.changed_players.clear();
        self.progress_updates.clear();
    }

    async fn flush_and_notify(&mut self, state: &AppState, conflict: &sea_query::OnConflict) {
        if self.flush(state, conflict).await {
            crate::crafting::notifications::progress(state, &mut self.progress_updates).await;
            crate::crafting::notifications::players(state, &mut self.changed_players);
            crate::crafting::notifications::buildings(state, &mut self.changed_buildings).await;
        } else {
            self.clear_notifications();
        }
    }

    fn upsert(&mut self, model: ::entity::progressive_action_state::Model) {
        self.deletes.remove(&model.entity_id);
        self.upserts.insert(model.entity_id, model);
    }

    fn delete(&mut self, id: i64) {
        self.upserts.remove(&id);
        self.deletes.insert(id);
    }

    async fn flush(&mut self, state: &AppState, conflict: &sea_query::OnConflict) -> bool {
        let writer = if self.upserts.len() >= LIVE_UNNEST_MIN_ROWS {
            Writer::Fixed(snapshot_write::progressive_actions)
        } else {
            Writer::Orm(conflict)
        };
        self.flush_with_writer(state, writer).await
    }

    async fn flush_with_writer(
        &mut self,
        state: &AppState,
        writer: Writer<'_, ::entity::progressive_action_state::Entity>,
    ) -> bool {
        let mut success = true;
        self.rows
            .extend(self.upserts.drain().map(|(_, model)| model));
        if let Err(error) = writer.write(&state.conn, &mut self.rows).await {
            tracing::error!(%error, "Error inserting ProgressiveActionState");
            success = false;
        }
        self.delete_ids.extend(self.deletes.drain());
        for ids in self.delete_ids.chunks(1000) {
            if let Err(error) = ::entity::progressive_action_state::Entity::delete_many()
                .filter(
                    ::entity::progressive_action_state::Column::EntityId.is_in(ids.iter().copied()),
                )
                .exec(&state.conn)
                .await
            {
                success = false;
                tracing::error!(ids = ?ids, %error, "Could not delete ProgressiveActionState");
            }
        }
        self.delete_ids.clear();
        // Preserve best-effort live persistence: failed operations are logged,
        // not retained forever and allowed to prevent worker shutdown.
        success
    }

    async fn reconcile_snapshot(
        &mut self,
        state: &AppState,
        conflict: &sea_query::OnConflict,
        data: Vec<ProgressiveActionState>,
        region: entity::shared::Region,
        batch_size: usize,
    ) {
        if !self.flush(state, conflict).await {
            tracing::error!(
                region,
                "Could not flush progressive actions before snapshot"
            );
            return;
        }
        if let Err(error) = crate::websocket::initial_sync::reconcile::<
            ::entity::progressive_action_state::Entity,
            _,
            _,
            _,
            _,
            _,
        >(
            &state.conn,
            ::entity::progressive_action_state::Column::Region,
            region,
            Writer::Fixed(snapshot_write::progressive_actions),
            batch_size,
            data.into_iter().map(|value| {
                ::entity::progressive_action_state::ModelBuilder::new(value)
                    .with_region(region)
                    .build()
            }),
            |model| model.entity_id,
            |ids| {
                sea_orm::Condition::all().add(
                    ::entity::progressive_action_state::Column::EntityId.is_in(ids.iter().copied()),
                )
            },
            |_, _| {},
        )
        .await
        {
            tracing::error!(%error, region, "Could not reconcile progressive actions");
        }
    }
}

fn live_upsert_conflict() -> sea_query::OnConflict {
    use entity::progressive_action_state::Column::*;
    sea_query::OnConflict::column(EntityId)
        .update_columns([
            BuildingEntityId,
            FunctionType,
            Progress,
            RecipeId,
            CraftCount,
            LastCritOutcome,
            OwnerEntityId,
            LockExpiration,
            Preparation,
            Region,
        ])
        .to_owned()
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../../benches/live-progressive-writes/replay.rs"]
mod live_writer_bench;

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{DbBackend, DbErr, MockDatabase, MockExecResult};

    fn wire(id: u64, progress: i32) -> ProgressiveActionState {
        ProgressiveActionState {
            entity_id: id,
            building_entity_id: 2,
            function_type: 3,
            progress,
            recipe_id: 4,
            craft_count: 5,
            last_crit_outcome: 0,
            owner_entity_id: 6,
            lock_expiration: spacetimedb_sdk::Timestamp::from_micros_since_unix_epoch(0),
            preparation: false,
        }
    }

    fn model(
        id: u64,
        progress: i32,
        region: entity::shared::Region,
    ) -> entity::progressive_action_state::Model {
        entity::progressive_action_state::ModelBuilder::new(wire(id, progress))
            .with_region(region)
            .build()
    }

    fn conflict() -> sea_query::OnConflict {
        use entity::progressive_action_state::Column;
        sea_query::OnConflict::column(Column::EntityId)
            .update_columns([Column::Progress, Column::Region])
            .to_owned()
    }

    #[tokio::test]
    async fn live_progress_notifies_the_claim_after_database_write() {
        use crate::websocket::OutboundWebSocketMessages;
        let building = entity::building_state::Model {
            entity_id: 2, claim_entity_id: 42, direction_index: 0,
            building_description_id: 3, constructed_by_player_entity_id: 0, region: 7,
        };
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![model(1, 200, 7)]])
            .append_query_results([vec![building]])
            .into_connection();
        let (out, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db.clone(), out, Default::default());
        let _client = state.subscribe_test_client(&[("claim_crafting", None), ("claim_craft_progress", Some(42)), ("player_craft_progress", Some(6))]).await;
        let (tx, rx) = crate::websocket::worker_channel::shutdown_channel(&state.shutdown);
        start_worker_progressive_action_state(state.clone(), rx, 100, Duration::from_secs(60));
        tx.send(SpacetimeUpdateMessages::Update { old: wire(1, 100), new: wire(1, 200), database_name: 7, event: None }).unwrap();
        tokio::time::timeout(Duration::from_secs(1), state.shutdown.drain()).await.unwrap();
        assert!(matches!(notifications.try_recv().unwrap(), OutboundWebSocketMessages::CraftProgressChanged { claim_id: Some(claim), player_id, craft_id, progress: 200, .. } if claim == "42" && player_id == "6" && craft_id == "1"));
        assert!(notifications.try_recv().is_err());
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 2);
        assert!(format!("{:?}", log[0]).contains("INSERT INTO"));
        assert!(format!("{:?}", log[1]).contains("SELECT"));
    }

    #[test]
    fn progress_updates_do_not_hide_structural_changes() {
        let old = wire(1, 10);
        let mut new = wire(1, 20);
        assert!(progress_only(&old, &new));
        new.recipe_id += 1;
        assert!(!progress_only(&old, &new));
        new = wire(1, 20);
        new.owner_entity_id += 1;
        assert!(!progress_only(&old, &new));
    }

    fn state(db: sea_orm::DatabaseConnection) -> AppState {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        AppState::new(db, tx, Default::default())
    }

    #[test]
    fn pending_actions_coalesce_and_supersede_by_primary_key() {
        let mut pending = PendingActions::default();
        pending.upsert(model(1, 1, 7));
        pending.upsert(model(2, 2, 7));
        for progress in 2..=100 {
            pending.upsert(model(1, progress, 8));
        }
        assert_eq!(pending.upserts.len(), 2);
        assert_eq!(pending.upserts[&1], model(1, 100, 8));
        pending.delete(1);
        pending.delete(1);
        assert_eq!(pending.deletes.len(), 1);
        assert!(!pending.upserts.contains_key(&1));
        pending.upsert(model(1, 200, 9));
        assert!(pending.deletes.is_empty());
        assert_eq!(pending.upserts[&1], model(1, 200, 9));
        assert_eq!(pending.upserts[&2], model(2, 2, 7));
    }

    #[tokio::test]
    async fn live_sql_shape_depends_on_distinct_upserts_only() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![model(1, 20, 7)]])
            .append_exec_results([MockExecResult::default(), MockExecResult::default()])
            .into_connection();
        let state = state(db.clone());
        let mut pending = PendingActions::default();
        let limit = LIVE_UNNEST_MIN_ROWS as u64;
        for count in [limit - 1, limit] {
            for id in 1..=count {
                pending.upsert(model(id, 10, 7));
                pending.upsert(model(id, 20, 7));
            }
            if count < limit {
                pending.delete(0);
            }
            assert!(pending.flush(&state, &live_upsert_conflict()).await);
        }
        let log = db.into_transaction_log();
        assert_eq!(
            log.len(),
            3,
            "one atomic upsert per batch and a separate delete"
        );
        assert!(log[0].statements()[0].sql.contains("VALUES"));
        assert!(log[1].statements()[0].sql.starts_with("DELETE"));
        let large = &log[2].statements()[0];
        assert!(large.sql.contains("FROM unnest("));
        assert_eq!(large.values.as_ref().unwrap().0.len(), 11);
    }

    #[tokio::test]
    async fn failed_large_upsert_attempts_deletes_and_suppresses_notifications() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_exec_errors([DbErr::Custom("upsert failed".into())])
            .append_exec_results([MockExecResult::default()])
            .into_connection();
        let (out, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db.clone(), out, Default::default());
        let _client = state
            .subscribe_test_client(&[("player_crafting", Some(6))])
            .await;
        let mut pending = PendingActions::default();
        for id in 1..=LIVE_UNNEST_MIN_ROWS as u64 {
            pending.upsert(model(id, 10, 7));
        }
        pending.delete(0);
        pending.changed_players.insert(6);
        pending
            .flush_and_notify(&state, &live_upsert_conflict())
            .await;
        assert!(pending.changed_players.is_empty());
        assert!(notifications.try_recv().is_err());
        assert!(pending.flush(&state, &live_upsert_conflict()).await);
        let log = db.into_transaction_log();
        assert_eq!(
            log.len(),
            2,
            "failed upserts are not retried on the next flush"
        );
        assert!(log[0].statements()[0].sql.contains("FROM unnest("));
        assert!(log[1].statements()[0].sql.starts_with("DELETE"));
    }

    #[tokio::test]
    async fn worker_drains_partial_batch_on_shutdown_without_waiting_for_timer() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![model(1, 200, 8)]])
            .append_exec_results([MockExecResult {
                last_insert_id: 0,
                rows_affected: 1,
            }])
            .into_connection();
        let state = state(db.clone());
        let (tx, rx) = crate::websocket::worker_channel::shutdown_channel(&state.shutdown);
        start_worker_progressive_action_state(state.clone(), rx, 100, Duration::from_secs(60));
        tx.send(SpacetimeUpdateMessages::Insert {
            new: wire(1, 100),
            database_name: 7,
            event: None,
        })
        .unwrap();
        tx.send(SpacetimeUpdateMessages::Update {
            old: wire(1, 100),
            new: wire(1, 200),
            database_name: 8,
            event: None,
        })
        .unwrap();
        tx.send(SpacetimeUpdateMessages::Remove {
            delete: wire(2, 50),
            database_name: 7,
            event: None,
        })
        .unwrap();
        tokio::time::timeout(Duration::from_secs(1), state.shutdown.drain())
            .await
            .unwrap();
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 2);
        assert!(format!("{:?}", log[0]).contains("INSERT INTO"));
        assert!(format!("{:?}", log[1]).contains("DELETE FROM"));
    }

    #[tokio::test]
    async fn ready_messages_cross_flush_boundaries_in_order_during_drain() {
        // All three are ready at once, but either the size cap or the deadline
        // requires separate writes. Coalescing across either would lose the delete.
        for (batch_size, delay) in [(1, Duration::from_secs(60)), (100, Duration::ZERO)] {
            let db = MockDatabase::new(DbBackend::Postgres)
                .append_query_results([vec![model(1, 10, 7)], vec![model(1, 20, 7)]])
                .append_exec_results([MockExecResult {
                    last_insert_id: 0,
                    rows_affected: 1,
                }])
                .into_connection();
            let state = state(db.clone());
            let (tx, rx) = crate::websocket::worker_channel::shutdown_channel(&state.shutdown);
            for msg in [
                SpacetimeUpdateMessages::Insert {
                    new: wire(1, 10),
                    database_name: 7,
                    event: None,
                },
                SpacetimeUpdateMessages::Remove {
                    delete: wire(1, 10),
                    database_name: 7,
                    event: None,
                },
                SpacetimeUpdateMessages::Insert {
                    new: wire(1, 20),
                    database_name: 7,
                    event: None,
                },
            ] {
                tx.send(msg).unwrap();
            }
            start_worker_progressive_action_state(state.clone(), rx, batch_size, delay);
            tokio::time::timeout(Duration::from_secs(1), state.shutdown.drain())
                .await
                .unwrap();
            let log = db.into_transaction_log();
            let operations: Vec<_> = log
                .iter()
                .map(|tx| tx.statements()[0].sql.split_whitespace().next().unwrap())
                .collect();
            assert_eq!(operations, ["INSERT", "DELETE", "INSERT"]);
        }
    }

    #[tokio::test]
    async fn snapshot_reads_follow_pending_live_writes() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![model(1, 200, 7)], vec![]])
            .into_connection();
        let mut pending = PendingActions::default();
        pending.upsert(model(1, 200, 7));
        pending
            .reconcile_snapshot(&state(db.clone()), &conflict(), vec![], 7, 100)
            .await;
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 2);
        assert!(format!("{:?}", log[0]).contains("INSERT INTO"));
        assert!(format!("{:?}", log[1]).contains("SELECT"));
        assert!(pending.upserts.is_empty() && pending.rows.is_empty());
    }

    #[tokio::test]
    async fn failed_live_flush_aborts_snapshot_and_keeps_best_effort_policy() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_errors([DbErr::Custom("live failure".into())])
            .into_connection();
        let mut pending = PendingActions::default();
        pending.upsert(model(1, 200, 7));
        pending
            .reconcile_snapshot(&state(db.clone()), &conflict(), vec![wire(1, 300)], 7, 100)
            .await;
        assert_eq!(
            db.into_transaction_log().len(),
            1,
            "no snapshot queries after failed flush"
        );
        assert!(pending.upserts.is_empty() && pending.rows.is_empty());
    }

    #[tokio::test]
    async fn failed_live_delete_aborts_snapshot() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_exec_errors([DbErr::Custom("delete failure".into())])
            .into_connection();
        let mut pending = PendingActions::default();
        pending.delete(1);
        pending
            .reconcile_snapshot(&state(db.clone()), &conflict(), vec![wire(1, 300)], 7, 100)
            .await;
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 1, "no snapshot queries after failed delete");
        assert!(format!("{log:?}").contains("DELETE FROM"));
        assert!(pending.deletes.is_empty() && pending.delete_ids.is_empty());
    }

    #[tokio::test]
    async fn failed_snapshot_upsert_never_deletes_stale_rows() {
        let keys = std::collections::BTreeMap::from([(
            "entity_id".to_string(),
            sea_orm::Value::from(9i64),
        )]);
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![keys]])
            .append_exec_errors([DbErr::Custom("snapshot failure".into())])
            .into_connection();
        PendingActions::default()
            .reconcile_snapshot(&state(db.clone()), &conflict(), vec![wire(1, 300)], 7, 100)
            .await;
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 2);
        assert!(!format!("{log:?}").contains("DELETE FROM"));
    }

    #[tokio::test]
    async fn failed_snapshot_key_read_never_writes_or_deletes() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_errors([DbErr::Custom("read failure".into())])
            .into_connection();
        PendingActions::default()
            .reconcile_snapshot(&state(db.clone()), &conflict(), vec![wire(1, 300)], 7, 100)
            .await;
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 1);
        assert!(format!("{log:?}").contains("SELECT"));
    }
}
