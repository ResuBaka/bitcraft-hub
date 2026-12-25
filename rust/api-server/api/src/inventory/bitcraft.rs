use crate::AppState;
use crate::inventory::resolve_pockets_for_sync;
use crate::websocket::batched_worker::BatchedWorker;
use crate::websocket::{OutboundWebSocketMessages, SpacetimeUpdateMessages};
// use chrono::DateTime;

use entity::inventory::ResolvedInventory;
use entity::shared::Region;
// use entity::inventory_changelog::TypeOfChange;
use crate::websocket::worker_channel::{UnboundedReceiver, UnboundedSender};
use futures::TryStreamExt;
use game_module::module_bindings::InventoryState;
use migration::{OnConflict, sea_query};
use sea_orm::{ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QuerySelect};
use sea_orm::{QueryFilter, TransactionTrait};
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::time::Duration;
use tokio::sync::mpsc::{Sender, channel};

pub(crate) type InventoryMessage = SpacetimeUpdateMessages<Option<InventoryState>>;

impl crate::websocket::ListenerRow<InventoryState> for Option<InventoryState> {
    fn old(_: &InventoryState) -> Self {
        None
    }
    fn live(row: &InventoryState) -> Self {
        Some(row.clone())
    }
    fn snapshot(rows: Vec<InventoryState>) -> Vec<Self> {
        // Option uses a niche in the row. The in-place Vec collection keeps
        // the snapshot allocation and moves each pocket vector, never cloning it.
        rows.into_iter().map(Some).collect()
    }
}

enum InventoryDbOperation {
    Upsert(Vec<::entity::inventory::Model>),
    UpsertChangelog(Vec<::entity::inventory_changelog::ActiveModel>),
    DeleteForRegion { ids: Vec<i64>, region: Region },
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../../benches/inventory-new-row/replay.rs"]
mod delivery_replay;

pub(crate) struct InventoryStateWorker {
    rx: UnboundedReceiver<InventoryMessage>,
    tx: UnboundedSender<InventoryMessage>,
    global_app_state: AppState,
    batch_size: usize,
    snapshot_write_bytes: std::num::NonZeroUsize,
    time_limit: Duration,
    db_tx: Sender<InventoryDbOperation>,
    messages: Vec<::entity::inventory::Model>,
    message_positions: HashMap<i64, usize>,
    messages_changed: Vec<::entity::inventory_changelog::ActiveModel>,
    messages_delete: HashMap<Region, Vec<i64>>,
    delete_positions: HashMap<(Region, i64), usize>,
}

impl InventoryStateWorker {
    pub(crate) fn new(
        global_app_state: AppState,
        batch_size: usize,
        time_limit: Duration,
        snapshot_write_bytes: std::num::NonZeroUsize,
    ) -> Self {
        let db_tx = start_inventory_state_db_worker(global_app_state.clone(), snapshot_write_bytes);
        let (tx, rx) =
            crate::websocket::worker_channel::shutdown_channel(&global_app_state.shutdown);
        Self {
            rx,
            tx,
            global_app_state,
            batch_size,
            snapshot_write_bytes,
            time_limit,
            db_tx,
            messages: Vec::new(),
            message_positions: HashMap::new(),
            messages_changed: Vec::new(),
            messages_delete: HashMap::new(),
            delete_positions: HashMap::new(),
        }
    }

    async fn queue_upserts(&self, messages: Vec<::entity::inventory::Model>) {
        if messages.is_empty() {
            return;
        }

        if let Err(error) = self
            .db_tx
            .send(InventoryDbOperation::Upsert(messages))
            .await
        {
            tracing::error!(
                error = error.to_string(),
                "Could not queue InventoryState upserts"
            );
        }
    }

    async fn queue_changelog_upserts(
        &self,
        messages: Vec<::entity::inventory_changelog::ActiveModel>,
    ) {
        if messages.is_empty() {
            return;
        }

        if let Err(error) = self
            .db_tx
            .send(InventoryDbOperation::UpsertChangelog(messages))
            .await
        {
            tracing::error!(
                error = error.to_string(),
                "Could not queue InventoryChangelog upserts"
            );
        }
    }

    async fn queue_region_deletes(&self, ids: Vec<i64>, region: Region) {
        if ids.is_empty() {
            return;
        }

        if let Err(error) = self
            .db_tx
            .send(InventoryDbOperation::DeleteForRegion { ids, region })
            .await
        {
            tracing::error!(
                error = error.to_string(),
                "Could not queue InventoryState region deletes"
            );
        }
    }

    async fn process_message(&mut self, msg: InventoryMessage) {
        match msg {
            SpacetimeUpdateMessages::Initial {
                data,
                database_name,
                batches,
            } => {
                self.handle_initial(data, database_name, batches).await;
            }
            SpacetimeUpdateMessages::Insert {
                new, database_name, ..
            } => {
                self.handle_insert(new.expect("inventory insert row"), database_name)
                    .await;
            }
            SpacetimeUpdateMessages::Update {
                new, database_name, ..
            } => {
                self.handle_update(new.expect("inventory update row"), database_name)
                    .await;
            }
            SpacetimeUpdateMessages::Remove {
                delete,
                database_name,
                ..
            } => {
                self.handle_remove(delete.expect("inventory remove row"), database_name)
                    .await;
            }
        }
    }

    async fn handle_initial<R: Send + Into<Option<InventoryState>>>(
        &mut self,
        data: Vec<R>,
        database_name: Region,
        batches: Option<crate::websocket::initial_batches::InitialBatches<R>>,
    ) {
        tracing::debug!("Count of inventory amount to work on {}", data.len());
        // Keep only IDs for stale-row detection, not another region-wide copy of
        // every inventory's pockets. Full existing rows are fetched one batch at a time.
        let mut known_ids = match async {
            let query = ::entity::inventory::Entity::find()
                .select_only()
                .column(::entity::inventory::Column::EntityId)
                .filter(::entity::inventory::Column::Region.eq(database_name))
                .into_tuple::<i64>();
            let mut rows = query.stream(&self.global_app_state.conn).await?;
            let mut ids = HashSet::new();
            while let Some(id) = rows.try_next().await? {
                ids.insert(id);
            }
            Ok::<_, sea_orm::DbErr>(ids)
            // Drop the stream and return its connection before comparisons/writes.
        }
        .await
        {
            Ok(ids) => ids,
            Err(error) => {
                tracing::error!(
                    %error,
                    region = database_name,
                    "Could not load inventory IDs; skipping initial reconciliation"
                );
                return;
            }
        };

        let incoming = crate::websocket::initial_batches::rows(data, batches)
            .map_ok(|r| r.into().expect("inventory initial row"));
        futures::pin_mut!(incoming);
        // Snapshot-local scratch space grows with the batch, not snapshot length.
        // Compare up to four groups concurrently. Each query streams its
        // pockets and releases its connection before any writes begin.
        let batch_size = if self.batch_size >= 1_000 {
            self.batch_size.saturating_mul(4).min(12_000)
        } else {
            self.batch_size.max(1)
        };
        let mut batch = Vec::new();
        let mut existing_ids = Vec::new();
        let mut positions = HashMap::new();
        let mut unchanged = HashSet::new();
        let mut changes = Vec::new();
        loop {
            if let Err(error) =
                fill_initial_batch(&mut incoming, &mut batch, batch_size, database_name).await
            {
                tracing::error!(%error, region = database_name, "Incomplete inventory snapshot; skipping stale-row deletion");
                return;
            }
            if batch.is_empty() {
                break;
            }

            existing_ids.clear();
            positions.clear();
            for (index, model) in batch.iter().enumerate() {
                if known_ids.contains(&model.entity_id) {
                    existing_ids.push(model.entity_id);
                    positions.entry(model.entity_id).or_insert(index);
                }
            }
            if !existing_ids.is_empty() {
                let compare = |ids: &[i64]| {
                    use sea_orm::{DbBackend, QueryTrait, StreamTrait};
                    let query = ::entity::inventory::Entity::find()
                        .filter(::entity::inventory::Column::Region.eq(database_name))
                        .filter(crate::websocket::initial_sync::bigint_keys_filter(
                            ::entity::inventory::Column::EntityId,
                            ids,
                        ))
                        .build(DbBackend::Postgres);
                    let batch = &batch;
                    let positions = &positions;
                    let db = &self.global_app_state.conn;
                    async move {
                        let mut matched = Vec::new();
                        let mut rows = db.stream_raw(query).await?;
                        while let Some(row) = rows.try_next().await? {
                            let id: i64 = row.try_get("", "entity_id")?;
                            let Some(&index) = positions.get(&id) else {
                                return Err(DbErr::Custom(
                                    "unexpected inventory comparison key".into(),
                                ));
                            };
                            if super::snapshot_compare::matches(&row, &batch[index])? {
                                matched.push(id);
                            }
                        }
                        Ok::<_, sea_orm::DbErr>(matched)
                    }
                };
                let reads = existing_ids.chunks(self.batch_size.max(1)).map(compare);
                match futures::future::try_join_all(reads).await {
                    Ok(groups) => unchanged.extend(groups.into_iter().flatten()),
                    Err(error) => {
                        // A partial/decode failure must not produce writes or deletes.
                        tracing::error!(%error, region = database_name, "Could not compare inventory batch; stopping initial reconciliation");
                        return;
                    }
                }
            }
            compare_initial_batch(&mut batch, &mut unchanged, &mut known_ids, &mut changes);
            if let Err(error) = super::snapshot_write::write_changes(
                &self.global_app_state.conn,
                &mut changes,
                self.snapshot_write_bytes,
            )
            .await
            {
                tracing::error!(%error, region = database_name, "Could not write inventory snapshot batch; skipping stale-row deletion");
                return;
            }
        }

        tracing::debug!("Count of inventory amount to delete {}", known_ids.len());

        let mut stale_ids = known_ids.into_iter();
        loop {
            let ids = stale_ids.by_ref().take(1_000).collect::<Vec<_>>();
            if ids.is_empty() {
                break;
            }
            self.queue_region_deletes(ids, database_name).await;
        }
    }

    async fn handle_insert(&mut self, new: InventoryState, database_name: Region) {
        let model: ::entity::inventory::Model = ::entity::inventory::ModelBuilder::new(new)
            .with_region(database_name)
            .build();

        if !self.global_app_state.tx.has_subscribers() {
            self.pending_upsert(model);
            return;
        }

        let mut player_owner_id = model.player_owner_entity_id;
        let mut nickname = super::bank_inventory_name(&model).map(str::to_owned);

        if model.player_owner_entity_id == 0
            && let Some(deployable_state) = self
                .global_app_state
                .deployable_state
                .get(&model.owner_entity_id)
        {
            player_owner_id = deployable_state.owner_id;
            nickname = Some(deployable_state.nickname.to_string());
        }

        if self.global_app_state.tx.is_interested(
            &crate::websocket::BroadcastTopics::inventory_insert(
                model.entity_id,
                model.owner_entity_id,
                player_owner_id,
            ),
        ) && let Some(pockets) =
            resolve_pockets_for_sync(&model.pockets, &self.global_app_state.catalog.snapshot())
        {
            let _ = self
                .global_app_state
                .tx
                .send(OutboundWebSocketMessages::InventoryInsert {
                    resolved_inventory: ResolvedInventory {
                        entity_id: model.entity_id,
                        region: model.region,
                        pockets,
                        inventory_index: model.inventory_index,
                        cargo_index: model.cargo_index,
                        owner_entity_id: model.owner_entity_id,
                        player_owner_entity_id: model.player_owner_entity_id,
                        nickname,
                        claim: None,
                    },
                    player_owner_id,
                });
        }

        self.pending_upsert(model);
    }

    async fn handle_update(&mut self, new: InventoryState, database_name: Region) {
        // let caller_identity = None;
        // let mut timestamp = None;

        // let new_model = new.clone();
        let model: ::entity::inventory::Model = ::entity::inventory::ModelBuilder::new(new)
            .with_region(database_name)
            .build();

        if self.global_app_state.tx.is_interested(
            &crate::websocket::BroadcastTopics::inventory_update(model.entity_id),
        ) && let Some(pockets) =
            resolve_pockets_for_sync(&model.pockets, &self.global_app_state.catalog.snapshot())
        {
            let _ = self
                .global_app_state
                .tx
                .send(OutboundWebSocketMessages::InventoryUpdate {
                    resolved_inventory: ResolvedInventory {
                        entity_id: model.entity_id,
                        region: model.region,
                        pockets,
                        inventory_index: model.inventory_index,
                        cargo_index: model.cargo_index,
                        owner_entity_id: model.owner_entity_id,
                        player_owner_entity_id: model.player_owner_entity_id,
                        nickname: None,
                        claim: None,
                    },
                });
        }

        self.pending_upsert(model);

        // if let Some(caller_identity) = caller_identity {
        //     let user_id = self
        //         .global_app_state
        //         .user_state
        //         .get(&caller_identity)
        //         .map(|entity_id| entity_id.to_owned() as i64);
        //     for (pocket_index, new_pocket) in new_model.pockets.iter().enumerate() {
        //         if pocket_index >= old.pockets.len() {
        //             tracing::warn!(
        //                 "Inventory new pocket amount is less then before ?!? Player {}, EntityId {}, OwnerEntityId {}, Pockets New {}, Pockets Old {} :: {} {}",
        //                 new_model.player_owner_entity_id,
        //                 new_model.entity_id,
        //                 new_model.owner_entity_id,
        //                 new_model.pockets.len(),
        //                 old.pockets.len(),
        //                 old.pockets.len(),
        //                 pocket_index
        //             );
        //             break;
        //         }
        //
        //         let old_pocket = &old.pockets[pocket_index];
        //
        //         let new_item_id = new_pocket.contents.as_ref().map(|c| c.item_id);
        //         let new_item_type = new_pocket.contents.as_ref().map(|c| c.item_type.into());
        //         let new_item_quantity = new_pocket.contents.as_ref().map(|c| c.quantity);
        //
        //         let old_item_id = old_pocket.contents.as_ref().map(|c| c.item_id);
        //         let old_item_type = old_pocket.contents.as_ref().map(|c| c.item_type.into());
        //         let old_item_quantity = old_pocket.contents.as_ref().map(|c| c.quantity);
        //
        //         if new_item_id == old_item_id
        //             && new_item_type == old_item_type
        //             && new_item_quantity == old_item_quantity
        //         {
        //             continue;
        //         }
        //
        //         let type_of_change = match (old_item_id, new_item_id) {
        //             (Some(_), None) => TypeOfChange::Remove,
        //             (None, Some(_)) => TypeOfChange::Add,
        //             (Some(old), Some(new)) => {
        //                 if old != new {
        //                     TypeOfChange::AddAndRemove
        //                 } else {
        //                     TypeOfChange::Update
        //                 }
        //             }
        //             _ => unreachable!("This type of change should never happen for an inventory"),
        //         };
        //
        //         self.messages_changed
        //             .push(::entity::inventory_changelog::ActiveModel {
        //                 id: NotSet,
        //                 entity_id: Set(new_model.entity_id as i64),
        //                 user_id: Set(user_id),
        //                 pocket_number: Set(pocket_index as i32),
        //                 old_item_id: Set(old_item_id),
        //                 old_item_type: Set(old_item_type),
        //                 old_item_quantity: Set(old_item_quantity),
        //                 new_item_id: Set(new_item_id),
        //                 new_item_type: Set(new_item_type),
        //                 new_item_quantity: Set(new_item_quantity),
        //                 type_of_change: Set(type_of_change),
        //                 timestamp: Set(DateTime::from_timestamp_micros(
        //                     timestamp.unwrap().to_micros_since_unix_epoch(),
        //                 )
        //                 .unwrap()),
        //             })
        //     }
        // }

        if self.messages_changed.len() >= self.batch_size {
            self.flush_changes().await;
        }
    }

    async fn handle_remove(&mut self, delete: InventoryState, database_name: Region) {
        let model: ::entity::inventory::Model = ::entity::inventory::ModelBuilder::new(delete)
            .with_region(database_name)
            .build();
        let id = model.entity_id;

        if self.global_app_state.tx.is_interested(
            &crate::websocket::BroadcastTopics::inventory_remove(model.entity_id),
        ) && let Some(pockets) =
            resolve_pockets_for_sync(&model.pockets, &self.global_app_state.catalog.snapshot())
        {
            let _ = self
                .global_app_state
                .tx
                .send(OutboundWebSocketMessages::InventoryRemove {
                    resolved_inventory: ResolvedInventory {
                        entity_id: model.entity_id,
                        region: model.region,
                        pockets,
                        inventory_index: model.inventory_index,
                        cargo_index: model.cargo_index,
                        owner_entity_id: model.owner_entity_id,
                        player_owner_entity_id: model.player_owner_entity_id,
                        nickname: None,
                        claim: None,
                    },
                });
        }

        self.pending_delete(id, database_name);
    }

    fn pending_upsert(&mut self, model: ::entity::inventory::Model) {
        let id = model.entity_id;
        let region = model.region;
        if let Some(index) = self.delete_positions.remove(&(region, id)) {
            let ids = self.messages_delete.get_mut(&region).unwrap();
            ids.swap_remove(index);
            if let Some(&moved_id) = ids.get(index) {
                self.delete_positions.insert((region, moved_id), index);
            }
        }
        if let Some(&index) = self.message_positions.get(&id) {
            self.messages[index] = model;
        } else {
            self.message_positions.insert(id, self.messages.len());
            self.messages.push(model);
        }
    }

    fn pending_delete(&mut self, id: i64, region: Region) {
        if let Some(&index) = self.message_positions.get(&id)
            && self.messages[index].region == region
        {
            self.message_positions.remove(&id);
            self.messages.swap_remove(index);
            if let Some(moved) = self.messages.get(index) {
                self.message_positions.insert(moved.entity_id, index);
            }
        }
        if let Entry::Vacant(entry) = self.delete_positions.entry((region, id)) {
            let ids = self.messages_delete.entry(region).or_default();
            entry.insert(ids.len());
            ids.push(id);
        }
    }

    async fn flush_messages(&mut self) {
        if self.messages.is_empty() {
            return;
        }

        let messages = std::mem::take(&mut self.messages);
        self.message_positions.clear();
        self.queue_upserts(messages).await;
    }

    async fn flush_changes(&mut self) {
        if self.messages_changed.is_empty() {
            return;
        }

        let messages = std::mem::take(&mut self.messages_changed);
        self.queue_changelog_upserts(messages).await;
    }

    async fn flush_deletes(&mut self) {
        if self.messages_delete.is_empty() {
            return;
        }

        tracing::debug!("InventoryState::Remove");
        let messages_delete = std::mem::take(&mut self.messages_delete);
        self.delete_positions.clear();
        for (region, ids) in messages_delete {
            self.queue_region_deletes(ids, region).await;
        }
    }
}

impl BatchedWorker for InventoryStateWorker {
    type Message = InventoryMessage;

    fn rx(&mut self) -> &mut UnboundedReceiver<Self::Message> {
        &mut self.rx
    }

    fn tx(&self) -> UnboundedSender<Self::Message> {
        self.tx.clone()
    }

    fn worker_name(&self) -> &'static str {
        "inventory_state"
    }

    fn batch_delay(&self) -> Duration {
        self.time_limit
    }

    fn should_flush(&self) -> bool {
        self.messages.len() >= self.batch_size
            || self.messages_changed.len() >= self.batch_size
            || self.delete_positions.len() >= self.batch_size
    }

    fn is_idle(&self) -> bool {
        self.messages.is_empty()
            && self.messages_changed.is_empty()
            && self.delete_positions.is_empty()
    }

    fn reset_batch(&mut self) {}

    async fn handle_message(&mut self, msg: Self::Message) {
        self.process_message(msg).await;
    }

    async fn flush(&mut self) {
        self.flush_messages().await;
        self.flush_changes().await;
        self.flush_deletes().await;
    }
}

async fn fill_initial_batch<I>(
    incoming: &mut I,
    batch: &mut Vec<::entity::inventory::Model>,
    batch_size: usize,
    region: Region,
) -> Result<(), sea_orm::DbErr>
where
    I: futures::Stream<Item = Result<InventoryState, sea_orm::DbErr>> + Unpin,
{
    while batch.len() < batch_size.max(1) {
        let Some(value) = incoming.try_next().await? else {
            break;
        };
        batch.push(
            ::entity::inventory::ModelBuilder::new(value)
                .with_region(region)
                .build(),
        );
    }
    Ok(())
}

fn compare_initial_batch(
    incoming: &mut Vec<::entity::inventory::Model>,
    unchanged: &mut HashSet<i64>,
    known_ids: &mut HashSet<i64>,
    changes: &mut Vec<::entity::inventory::Model>,
) {
    for model in incoming.drain(..) {
        known_ids.remove(&model.entity_id);
        if !unchanged.remove(&model.entity_id) {
            changes.push(model);
        }
    }
    unchanged.clear();
}

fn start_inventory_state_db_worker(
    global_app_state: AppState,
    write_bytes: std::num::NonZeroUsize,
) -> Sender<InventoryDbOperation> {
    let (tx, mut rx) = channel(5);
    let on_conflict_changelog = sea_query::OnConflict::columns([
        ::entity::inventory_changelog::Column::Id,
        ::entity::inventory_changelog::Column::Timestamp,
    ])
    .update_columns([
        ::entity::inventory_changelog::Column::EntityId,
        ::entity::inventory_changelog::Column::UserId,
        ::entity::inventory_changelog::Column::PocketNumber,
        ::entity::inventory_changelog::Column::OldItemId,
        ::entity::inventory_changelog::Column::OldItemType,
        ::entity::inventory_changelog::Column::OldItemQuantity,
        ::entity::inventory_changelog::Column::NewItemId,
        ::entity::inventory_changelog::Column::NewItemType,
        ::entity::inventory_changelog::Column::NewItemQuantity,
        ::entity::inventory_changelog::Column::TypeOfChange,
        ::entity::inventory_changelog::Column::Timestamp,
    ])
    .to_owned();

    global_app_state.shutdown.clone().spawn_worker(async move {
        let mut pending = None;
        loop {
            let operation = match pending.take() {
                Some(op) => op,
                None => match rx.recv().await {
                    Some(op) => op,
                    None => break,
                },
            };
            match operation {
                InventoryDbOperation::Upsert(messages) => {
                    if let Err(error) = write_ready_inventory(
                        &global_app_state.conn,
                        messages,
                        write_bytes,
                        &mut rx,
                        &mut pending,
                    )
                    .await
                    {
                        tracing::error!(%error, "Could not write live inventory flush");
                    }
                }
                InventoryDbOperation::UpsertChangelog(messages) => {
                    let mut messages = messages;
                    insert_multiple_inventory_changelog(
                        &global_app_state,
                        &on_conflict_changelog,
                        &mut messages,
                    )
                    .await;
                }
                InventoryDbOperation::DeleteForRegion { ids, region } => {
                    delete_multiple_inventory(&global_app_state.conn, &ids, region).await;
                }
            }
        }
    });

    tx
}

async fn write_ready_inventory(
    db: &DatabaseConnection,
    messages: Vec<entity::inventory::Model>,
    limit: std::num::NonZeroUsize,
    rx: &mut tokio::sync::mpsc::Receiver<InventoryDbOperation>,
    pending: &mut Option<InventoryDbOperation>,
) -> Result<(), DbErr> {
    use sea_orm::ConnectionTrait;
    let txn = db.begin().await?;
    let start = tokio::time::Instant::now();
    super::snapshot_write::write_live(&txn, messages, limit).await?;
    for _ in 1..5 {
        if start.elapsed() >= Duration::from_millis(100) {
            break;
        }
        let Ok(next) = rx.try_recv() else { break };
        if let InventoryDbOperation::DeleteForRegion { ids, region } = &next
            && ids.len() <= 1000
            && !db.is_mock_connection()
        {
            let savepoint = txn.begin().await?;
            let result = entity::inventory::Entity::delete_many()
                .filter(entity::inventory::Column::Region.eq(*region))
                .filter(crate::websocket::initial_sync::bigint_keys_filter(
                    entity::inventory::Column::EntityId,
                    ids,
                ))
                .exec(&savepoint)
                .await;
            if result.is_err() {
                // Retry separately, with the original deadlock splitting policy.
                savepoint.rollback().await?;
                *pending = Some(next);
                break;
            }
            savepoint.commit().await?;
            continue;
        }
        let InventoryDbOperation::Upsert(messages) = next else {
            *pending = Some(next);
            break;
        };
        let savepoint = txn.begin().await?;
        if let Err(error) = super::snapshot_write::write_live(&savepoint, messages, limit).await {
            savepoint.rollback().await?;
            tracing::error!(%error, "Could not write live inventory flush");
            break;
        }
        savepoint.commit().await?;
    }
    txn.commit().await
}

async fn delete_multiple_inventory(conn: &DatabaseConnection, ids: &[i64], region: Region) {
    use entity::inventory::{Column, Entity};

    const RETRY_DELAYS_MS: [u64; 3] = [50, 100, 200];
    let mut pending = Vec::new();
    for chunk in ids.chunks(1000) {
        pending.push((chunk, 0));
        while let Some((batch, depth)) = pending.pop() {
            let delete = Entity::delete_many()
                .filter(Column::Region.eq(region))
                .filter(Column::EntityId.is_in(batch.iter().copied()));
            let Err(error) = delete.exec(conn).await else {
                continue;
            };

            if is_postgres_deadlock(&error)
                && let Some(&delay_ms) = RETRY_DELAYS_MS.get(depth)
            {
                let retry_size = batch.len().div_ceil(2);
                tracing::warn!(
                    ?region,
                    count = batch.len(),
                    retry_size,
                    delay_ms,
                    "Retrying deadlocked inventory delete"
                );
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                // The stack processes the left half first. A singleton retries on its own.
                let (left, right) = batch.split_at(retry_size);
                if !right.is_empty() {
                    pending.push((right, depth + 1));
                }
                pending.push((left, depth + 1));
            } else {
                tracing::error!(
                    %error, ?region, count = batch.len(), first_id = batch[0],
                    "Could not delete inventory batch"
                );
            }
        }
    }
}

fn is_postgres_deadlock(error: &DbErr) -> bool {
    matches!(error, DbErr::Exec(sea_orm::RuntimeErr::SqlxError(source))
        if source.as_database_error().and_then(|e| e.code()).as_deref() == Some("40P01"))
}

async fn insert_multiple_inventory_changelog(
    global_app_state: &AppState,
    on_conflict: &OnConflict,
    messages: &mut Vec<::entity::inventory_changelog::ActiveModel>,
) {
    if messages.is_empty() {
        return;
    }

    let insert = ::entity::inventory_changelog::Entity::insert_many(messages.iter().cloned())
        .on_conflict(on_conflict.clone())
        .exec(&global_app_state.conn)
        .await;

    if let Err(e) = insert {
        tracing::error!("Error inserting InventoryChangelog chunk: {}", e);
    }

    messages.clear();
}

#[cfg(test)]
mod initial_reconciliation_tests {
    use super::*;
    use crate::inventory::db_row::mock_row;
    use entity::inventory::{ItemStack, ItemType, Model, Pocket};
    use sea_orm::{DatabaseConnection, DbBackend, DbErr, MockDatabase, MockExecResult};

    #[tokio::test]
    #[ignore = "requires INVENTORY_LIVE_TEST_URL (PostgreSQL); uses session-local objects"]
    async fn inventory_delete_splits_only_deadlocked_batches_and_preserves_region() {
        use sea_orm::{ConnectOptions, ConnectionTrait, Database, Statement};

        let mut opts = ConnectOptions::new(std::env::var("INVENTORY_LIVE_TEST_URL").unwrap());
        opts.max_connections(1);
        let db = Database::connect(opts).await.unwrap();
        // Sequence increments survive statement rollback, so each failure is observable.
        db.execute_unprepared(
            "CREATE TEMP TABLE inventory (entity_id bigint PRIMARY KEY, region smallint);
             CREATE TEMP SEQUENCE attempts;
             CREATE FUNCTION pg_temp.fail_delete() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF nextval('pg_temp.attempts') <= TG_ARGV[1]::int
                    OR (SELECT count(*) FROM deleted) > 1 THEN
                     RAISE EXCEPTION 'injected delete failure' USING ERRCODE = TG_ARGV[0];
                 END IF;
                 RETURN NULL;
             END $$",
        )
        .await
        .unwrap();

        for (ids, code, failures, attempts, remaining) in [
            // Multi-row deletes always deadlock; only smaller statements can succeed.
            (&[1_i64, 2, 3, 4, 5][..], "40P01", 0, 7_i64, vec![5_i64]),
            (&[1][..], "40P01", 1, 2, vec![2, 3, 4, 5]),
            (&[1][..], "40P01", 5, 4, vec![1, 2, 3, 4, 5]),
            // Exhausting the left half still lets the right half commit.
            (&[1, 2][..], "40P01", 4, 5, vec![1, 3, 4, 5]),
            (&[1, 2][..], "23503", 1, 1, vec![1, 2, 3, 4, 5]),
        ] {
            db.execute_unprepared(&format!(
                "TRUNCATE pg_temp.inventory;
                 INSERT INTO pg_temp.inventory VALUES (1, 7), (2, 7), (3, 7), (4, 7), (5, 8);
                 ALTER SEQUENCE pg_temp.attempts RESTART WITH 1;
                 CREATE OR REPLACE TRIGGER fail_delete AFTER DELETE ON pg_temp.inventory
                 REFERENCING OLD TABLE AS deleted
                 FOR EACH STATEMENT EXECUTE FUNCTION pg_temp.fail_delete('{code}', '{failures}')"
            ))
            .await
            .unwrap();
            delete_multiple_inventory(&db, ids, 7).await;

            let result = db.query_one_raw(Statement::from_string(DbBackend::Postgres,
                "SELECT last_value, ARRAY(SELECT entity_id FROM pg_temp.inventory ORDER BY entity_id) AS remaining
                 FROM pg_temp.attempts"))
                .await.unwrap().unwrap();
            assert_eq!(result.try_get::<i64>("", "last_value").unwrap(), attempts);
            assert_eq!(
                result.try_get::<Vec<i64>>("", "remaining").unwrap(),
                remaining
            );
        }
    }

    fn reconcile_initial_batch(
        mut incoming: Vec<Model>,
        existing: Vec<Model>,
        known_ids: &mut HashSet<i64>,
    ) -> Vec<Model> {
        let mut saved: HashMap<_, _> = existing.into_iter().map(|m| (m.entity_id, m)).collect();
        let mut unchanged = incoming
            .iter()
            .filter(|m| saved.remove(&m.entity_id).as_ref() == Some(*m))
            .map(|m| m.entity_id)
            .collect();
        let mut changes = Vec::new();
        compare_initial_batch(&mut incoming, &mut unchanged, known_ids, &mut changes);
        changes
    }

    fn inventory(id: i64) -> Model {
        Model {
            entity_id: id,
            pockets: vec![Pocket {
                volume: 20,
                contents: Some(ItemStack {
                    item_id: 1,
                    quantity: 5,
                    item_type: ItemType::Item,
                    durability: Some(100),
                }),
                locked: false,
            }],
            inventory_index: 0,
            cargo_index: 0,
            owner_entity_id: 10,
            player_owner_entity_id: 20,
            region: 1,
        }
    }

    #[tokio::test]
    #[ignore = "requires INVENTORY_LIVE_TEST_URL; uses a session-local table"]
    async fn grouped_inventory_preserves_valid_flushes_and_delete_order() {
        use sea_orm::{ConnectOptions, ConnectionTrait, Database};
        let mut opts = ConnectOptions::new(std::env::var("INVENTORY_LIVE_TEST_URL").unwrap());
        opts.max_connections(1);
        let db = Database::connect(opts).await.unwrap();
        db.execute_unprepared(
            "CREATE TEMP TABLE inventory (entity_id bigint PRIMARY KEY,
            pockets jsonb NOT NULL, inventory_index integer NOT NULL CHECK (inventory_index >= 0),
            cargo_index integer NOT NULL, owner_entity_id bigint NOT NULL,
            player_owner_entity_id bigint NOT NULL, region smallint NOT NULL)",
        )
        .await
        .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db.clone(), tx, Default::default());
        let worker = start_inventory_state_db_worker(state.clone(), std::num::NonZeroUsize::MIN);
        let mut invalid = inventory(4);
        invalid.inventory_index = -1;
        for operation in [
            InventoryDbOperation::Upsert(vec![inventory(1), inventory(2)]),
            InventoryDbOperation::Upsert(vec![inventory(3), invalid]),
            InventoryDbOperation::Upsert(vec![inventory(5)]),
            InventoryDbOperation::DeleteForRegion {
                ids: vec![2, 5],
                region: 1,
            },
            InventoryDbOperation::Upsert(vec![inventory(2)]),
        ] {
            worker.send(operation).await.unwrap();
        }
        drop(worker);
        state.shutdown.drain().await;
        let mut rows = entity::inventory::Entity::find().all(&db).await.unwrap();
        rows.sort_by_key(|row| row.entity_id);
        assert_eq!(rows, [inventory(1), inventory(2)]);
    }

    fn raw_inventory(id: u64) -> InventoryState {
        use game_module::module_bindings as raw;
        InventoryState {
            entity_id: id,
            pockets: vec![raw::Pocket {
                volume: 20,
                contents: Some(raw::ItemStack {
                    item_id: 1,
                    quantity: 5,
                    item_type: raw::ItemType::Item,
                    durability: Some(100),
                }),
                locked: false,
            }],
            inventory_index: 0,
            cargo_index: 0,
            owner_entity_id: 10,
            player_owner_entity_id: 20,
        }
    }

    fn key_row(id: i64) -> std::collections::BTreeMap<String, sea_orm::Value> {
        [("0".to_owned(), id.into())].into()
    }

    fn test_worker(state: AppState, batch_size: usize, delay: Duration) -> InventoryStateWorker {
        InventoryStateWorker::new(
            state,
            batch_size,
            delay,
            crate::config::DatabaseConfig::default().inventory_snapshot_write_bytes,
        )
    }

    fn snapshot_worker(
        db: DatabaseConnection,
        batch_size: usize,
    ) -> (
        InventoryStateWorker,
        tokio::sync::mpsc::Receiver<InventoryDbOperation>,
    ) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db, tx, Default::default());
        let mut worker = test_worker(state, batch_size, Duration::from_millis(200));
        // Keep stale deletes observable without running them asynchronously.
        let (db_tx, db_rx) = channel(5);
        worker.db_tx = db_tx;
        (worker, db_rx)
    }

    #[tokio::test]
    async fn projected_snapshots_retain_owned_rows_and_finish_before_live_delivery() {
        use crate::websocket::{ListenerRow, initial_batches};
        for batch_rows in [0, 2] {
            let db = MockDatabase::new(DbBackend::Postgres)
                .append_query_results([vec![key_row(9)]])
                .append_exec_results([MockExecResult::default()])
                .into_connection();
            let (worker, mut writes) = snapshot_worker(db.clone(), 10);
            let input: Vec<_> = (1..=3).map(raw_inventory).collect();
            let outer = input.as_ptr().cast::<()>();
            let pockets = input.iter().map(|r| r.pockets.as_ptr()).collect::<Vec<_>>();
            let snapshot: Vec<Option<InventoryState>> = ListenerRow::snapshot(input);
            assert_eq!(snapshot.as_ptr().cast::<()>(), outer);
            assert!(
                snapshot
                    .iter()
                    .zip(pockets)
                    .all(|(r, ptr)| { r.as_ref().unwrap().pockets.as_ptr() == ptr })
            );
            let sender = worker.tx();
            initial_batches::send_initial("inventory_state", &sender, snapshot, 14, batch_rows);
            let old = raw_inventory(1);
            let mut updated = old.clone();
            updated.pockets[0].volume = 73;
            let old_slot = Option::old(&old);
            assert!(old_slot.is_none());
            sender
                .send(InventoryMessage::Update {
                    old: old_slot,
                    new: ListenerRow::live(&updated),
                    event: None,
                    database_name: 14,
                })
                .unwrap();
            let shutdown = worker.global_app_state.shutdown.clone();
            worker.start(&shutdown);
            tokio::time::timeout(Duration::from_secs(3), shutdown.drain())
                .await
                .unwrap();
            assert!(
                sender
                    .send(InventoryMessage::Remove {
                        delete: ListenerRow::live(&updated),
                        event: None,
                        database_name: 14,
                    })
                    .is_err()
            );
            assert!(matches!(
                writes.try_recv().unwrap(),
                InventoryDbOperation::DeleteForRegion { ids, region } if ids == [9] && region == 14
            ));
            let InventoryDbOperation::Upsert(rows) = writes.try_recv().unwrap() else {
                panic!("expected live flush");
            };
            assert_eq!(
                rows,
                [::entity::inventory::ModelBuilder::new(updated)
                    .with_region(14)
                    .build()]
            );
            assert!(writes.try_recv().is_err());
            assert_eq!(
                db.into_transaction_log().len(),
                2,
                "snapshot read then batch insert"
            );
        }
    }

    #[tokio::test]
    async fn failed_second_inventory_read_prevents_all_snapshot_changes() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([(1..=1002).map(key_row).collect::<Vec<_>>()])
            .append_query_results([vec![mock_row(&inventory(1))]])
            .append_query_errors([DbErr::Custom("second group unavailable".into())])
            .into_connection();
        let (mut worker, mut deletes) = snapshot_worker(db.clone(), 1000);
        let rows = (1..=1001).map(raw_inventory).collect();
        worker.handle_initial(rows, 1, None).await;
        assert!(deletes.try_recv().is_err());
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 3);
        assert!(!format!("{log:?}").contains("INSERT INTO"));
    }

    #[tokio::test]
    async fn snapshot_streams_typed_comparisons_and_queues_only_region_scoped_stale_ids() {
        let unchanged = inventory(1);
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![key_row(1), key_row(2), key_row(9)]])
            .append_query_results([vec![mock_row(&unchanged), mock_row(&inventory(2))]])
            .append_exec_results([MockExecResult::default(), MockExecResult::default()])
            .into_connection();
        let (mut worker, mut deletes) = snapshot_worker(db.clone(), 2);
        let mut changed_raw = raw_inventory(2);
        changed_raw.pockets[0].contents.as_mut().unwrap().quantity = 10;
        worker
            .handle_initial(
                vec![raw_inventory(1), changed_raw, raw_inventory(3)],
                1,
                None,
            )
            .await;
        let InventoryDbOperation::DeleteForRegion { ids, region } = deletes.try_recv().unwrap()
        else {
            panic!("expected region-scoped stale deletes");
        };
        assert_eq!(ids, [9]);
        assert_eq!(region, 1);
        assert!(deletes.try_recv().is_err());
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 4, "key read, comparison, two batched writes");
        assert!(format!("{:?}", log[2]).contains("INSERT INTO"));
        assert!(format!("{:?}", log[3]).contains("INSERT INTO"));
    }

    #[tokio::test]
    async fn partial_key_decode_failure_never_compares_writes_or_queues_deletes() {
        let mut invalid = key_row(2);
        invalid.insert("0".to_owned(), "not an ID".into());
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![key_row(1), invalid]])
            .into_connection();
        let (mut worker, mut deletes) = snapshot_worker(db.clone(), 2);
        worker.handle_initial(vec![raw_inventory(1)], 1, None).await;
        assert!(deletes.try_recv().is_err());
        assert_eq!(db.into_transaction_log().len(), 1);
    }

    #[tokio::test]
    async fn partial_typed_json_decode_failure_never_writes_or_queues_deletes() {
        let mut invalid = mock_row(&inventory(2));
        invalid.insert(
            "pockets".to_owned(),
            serde_json::json!({"invalid": true}).into(),
        );
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![key_row(1), key_row(2), key_row(9)]])
            .append_query_results([vec![mock_row(&inventory(1)), invalid]])
            .into_connection();
        let (mut worker, mut deletes) = snapshot_worker(db.clone(), 2);
        worker
            .handle_initial(vec![raw_inventory(1), raw_inventory(2)], 1, None)
            .await;
        assert!(deletes.try_recv().is_err());
        assert_eq!(db.into_transaction_log().len(), 2);
    }

    #[tokio::test]
    async fn failed_snapshot_upsert_stops_before_later_batches_and_stale_deletes() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![key_row(9)]])
            .append_exec_results([MockExecResult::default()])
            .append_exec_errors([DbErr::Custom("write failed".into())])
            .into_connection();
        let (mut worker, mut deletes) = snapshot_worker(db.clone(), 3);
        worker.snapshot_write_bytes = std::num::NonZeroUsize::MIN;
        worker
            .handle_initial(
                vec![raw_inventory(1), raw_inventory(2), raw_inventory(3)],
                1,
                None,
            )
            .await;
        assert!(deletes.try_recv().is_err());
        let log = db.into_transaction_log();
        assert_eq!(log.len(), 2, "keys and one atomic comparison batch");
        assert_eq!(log[1].statements().last().unwrap().sql, "ROLLBACK");
    }

    #[tokio::test]
    async fn zero_batch_size_still_processes_rows_one_at_a_time() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([
                Vec::<std::collections::BTreeMap<String, sea_orm::Value>>::new(),
            ])
            .append_exec_results([MockExecResult::default(), MockExecResult::default()])
            .into_connection();
        let (mut worker, mut deletes) = snapshot_worker(db.clone(), 0);
        worker
            .handle_initial(vec![raw_inventory(1), raw_inventory(2)], 1, None)
            .await;
        assert!(deletes.try_recv().is_err());
        assert_eq!(db.into_transaction_log().len(), 3);
    }

    #[test]
    fn comparison_drains_and_clears_rows_but_reuses_scratch_allocations() {
        let mut incoming = Vec::with_capacity(2);
        let mut existing = HashSet::with_capacity(2);
        let mut changes = Vec::with_capacity(2);
        let mut known_ids = HashSet::from([1, 2, 3, 4, 9]);
        let input_storage = incoming.as_ptr();
        let change_storage = changes.as_ptr();
        let map_capacity = existing.capacity();
        for first_id in [1, 3] {
            incoming.extend([inventory(first_id), inventory(first_id + 1)]);
            existing.insert(first_id);
            // Scratch keys must not survive the batch.
            existing.insert(99);
            compare_initial_batch(&mut incoming, &mut existing, &mut known_ids, &mut changes);
            assert!(incoming.is_empty() && existing.is_empty());
            assert_eq!(changes, [inventory(first_id + 1)]);
            assert_eq!(incoming.as_ptr(), input_storage);
            assert_eq!(changes.as_ptr(), change_storage);
            assert_eq!(existing.capacity(), map_capacity);
            // The actual writer also consumes with drain rather than taking the Vec.
            drop(changes.drain(..));
        }
        assert_eq!(known_ids, HashSet::from([9]));
    }

    #[tokio::test]
    async fn partial_incoming_error_is_propagated_before_comparing_the_batch() {
        let mut incoming = futures::stream::iter([
            Ok(raw_inventory(1)),
            Ok(raw_inventory(2)),
            Ok(raw_inventory(3)),
            Err(DbErr::Custom("snapshot interrupted".into())),
            Ok(raw_inventory(4)),
        ]);
        let mut batch = Vec::with_capacity(2);
        let allocation = batch.as_ptr();
        fill_initial_batch(&mut incoming, &mut batch, 2, 1)
            .await
            .unwrap();
        assert_eq!(batch, [inventory(1), inventory(2)]);
        batch.clear();
        assert_eq!(
            fill_initial_batch(&mut incoming, &mut batch, 2, 1)
                .await
                .unwrap_err(),
            DbErr::Custom("snapshot interrupted".into())
        );
        assert_eq!(
            batch,
            [inventory(3)],
            "partial batch must not be reported complete"
        );
        assert_eq!(batch.as_ptr(), allocation);
        assert_eq!(incoming.try_next().await.unwrap().unwrap().entity_id, 4);
    }

    #[test]
    fn only_new_and_changed_rows_are_upserted_and_missing_ids_remain() {
        let unchanged = inventory(1);
        let mut changed = inventory(2);
        changed.pockets[0].contents.as_mut().unwrap().quantity = 10;
        let mut known_ids = HashSet::from([1, 2, 3]);

        let changes = reconcile_initial_batch(
            vec![unchanged.clone(), changed.clone(), inventory(4)],
            vec![unchanged, inventory(2)],
            &mut known_ids,
        );

        assert_eq!(changes, vec![changed, inventory(4)]);
        assert_eq!(known_ids, HashSet::from([3]));
    }

    #[tokio::test]
    async fn flushing_transfers_allocations_and_leaves_zero_capacity_buffers() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(
            sea_orm::DatabaseConnection::default(),
            tx,
            Default::default(),
        );
        let mut worker = test_worker(state, 3_000, Duration::from_millis(200));
        // Capture queue operations rather than executing database writes.
        let (db_tx, mut db_rx) = channel(5);
        worker.db_tx = db_tx;
        let model = inventory(1);
        worker.pending_upsert(inventory(1));
        let allocation = worker.messages.as_ptr();
        worker.flush_messages().await;
        assert_eq!(worker.messages.capacity(), 0);
        assert!(worker.message_positions.is_empty());
        let InventoryDbOperation::Upsert(rows) = db_rx.recv().await.unwrap() else {
            panic!("expected upsert")
        };
        assert_eq!(rows.as_ptr(), allocation);
        assert_eq!(rows, [model]);

        worker.messages_changed.push(Default::default());
        let allocation = worker.messages_changed.as_ptr();
        worker.flush_changes().await;
        assert_eq!(worker.messages_changed.capacity(), 0);
        let InventoryDbOperation::UpsertChangelog(rows) = db_rx.recv().await.unwrap() else {
            panic!("expected changelog")
        };
        assert_eq!(rows.as_ptr(), allocation);
        assert_eq!(rows.len(), 1);

        worker.pending_delete(1, 7);
        worker.pending_delete(2, 7);
        let allocation = worker.messages_delete[&7].as_ptr();
        worker.flush_deletes().await;
        assert_eq!(worker.messages_delete.capacity(), 0);
        assert!(worker.delete_positions.is_empty());
        let InventoryDbOperation::DeleteForRegion { ids, region: 7 } = db_rx.recv().await.unwrap()
        else {
            panic!("expected deletes")
        };
        assert_eq!(ids.as_ptr(), allocation);
        assert_eq!(ids, [1, 2]);

        // A later batch still works, without a preallocated replacement buffer.
        worker.pending_upsert(inventory(3));
        worker.flush_messages().await;
        assert_eq!(worker.messages.capacity(), 0);
        let InventoryDbOperation::Upsert(rows) = db_rx.recv().await.unwrap() else {
            panic!("expected next upsert")
        };
        assert_eq!(rows, [inventory(3)]);
        worker.flush_messages().await;
        worker.flush_changes().await;
        worker.flush_deletes().await;
        assert!(db_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn indexed_pending_operations_match_latest_primary_key_state_and_repair_swaps() {
        let (mut worker, _db) = snapshot_worker(DatabaseConnection::default(), 3000);
        let mut expected = HashMap::new();
        for round in 0..512i64 {
            let id = (round * 17) % 23;
            let region = (id % 3) as Region;
            if round % 5 == 0 {
                worker.pending_delete(id, region);
                worker.pending_delete(id, region); // repeated removes must not leave stale duplicates
                expected.insert(id, None);
            } else {
                let mut model = inventory(id);
                model.region = region;
                model.inventory_index = round as i32;
                worker.pending_upsert(model.clone());
                expected.insert(id, Some(model));
            }
            assert_eq!(worker.message_positions.len(), worker.messages.len());
            let delete_count: usize = worker.messages_delete.values().map(Vec::len).sum();
            assert_eq!(worker.delete_positions.len(), delete_count);
            for (index, row) in worker.messages.iter().enumerate() {
                let id = row.entity_id;
                assert_eq!(worker.message_positions.get(&id), Some(&index));
                assert_eq!(expected[&id].as_ref(), Some(row));
                assert!(!worker.delete_positions.contains_key(&(row.region, id)));
            }
            for (&region, ids) in &worker.messages_delete {
                for (index, id) in ids.iter().enumerate() {
                    assert_eq!(worker.delete_positions.get(&(region, *id)), Some(&index));
                    assert_eq!(expected[id], None);
                    assert!(!worker.message_positions.contains_key(id));
                }
            }
            assert_eq!(worker.messages.len() + delete_count, expected.len());
        }
    }

    #[tokio::test]
    async fn late_delete_from_old_region_preserves_transferred_inventory() {
        let (mut worker, mut operations) = snapshot_worker(DatabaseConnection::default(), 100);
        worker.handle_insert(raw_inventory(1), 14).await;
        worker.handle_remove(raw_inventory(1), 8).await;
        worker.flush().await;

        assert!(
            matches!(operations.try_recv().unwrap(), InventoryDbOperation::Upsert(rows)
            if rows.len() == 1 && rows[0].entity_id == 1 && rows[0].region == 14)
        );
        assert!(matches!(operations.try_recv().unwrap(),
            InventoryDbOperation::DeleteForRegion { ids, region: 8 } if ids == [1]));
    }

    #[tokio::test]
    async fn unsubscribed_inventory_still_persists_and_owner_subscription_enables_notifications() {
        use crate::inventory::resolution_tests::{cargo_description, item_description};
        let (tx, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(DatabaseConnection::default(), tx, Default::default());
        state.catalog.upsert_item(item_description());
        state.catalog.upsert_cargo(cargo_description());
        let mut worker = test_worker(state.clone(), 100, Duration::from_secs(60));
        let (db_tx, mut operations) = channel(5);
        worker.db_tx = db_tx;

        worker.handle_insert(raw_inventory(1), 1).await;
        worker.handle_update(raw_inventory(2), 1).await;
        worker.handle_remove(raw_inventory(3), 1).await;
        assert!(notifications.try_recv().is_err());
        worker.flush().await;
        assert!(
            matches!(operations.try_recv().unwrap(), InventoryDbOperation::Upsert(rows) if rows.len() == 2)
        );
        assert!(
            matches!(operations.try_recv().unwrap(), InventoryDbOperation::DeleteForRegion { ids, region: 1 } if ids == [3])
        );

        let _subscriber = state
            .subscribe_test_client(&[("inventory_insert_owner", Some(10))])
            .await;
        worker.handle_insert(raw_inventory(4), 1).await;
        assert!(
            matches!(notifications.try_recv().unwrap(), OutboundWebSocketMessages::InventoryInsert { resolved_inventory, .. } if resolved_inventory.entity_id == 4)
        );
        worker.handle_update(raw_inventory(4), 1).await;
        worker.handle_remove(raw_inventory(4), 1).await;
        assert!(
            notifications.try_recv().is_err(),
            "insert interest must not enable updates/removes"
        );
        assert_eq!(worker.messages_delete[&1], [4]);
    }

    #[tokio::test]
    async fn persistence_coalesces_without_dropping_notifications_or_changelog_entries() {
        use crate::inventory::resolution_tests::{cargo_description, item_description};
        use crate::websocket::ListenerRow;
        let (tx, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(DatabaseConnection::default(), tx, Default::default());
        let _subscriber = state
            .subscribe_test_client(&[
                ("inventory_insert", Some(1)),
                ("inventory_insert", Some(2)),
                ("inventory_update", Some(1)),
                ("inventory_remove", Some(1)),
                ("inventory_remove", Some(2)),
            ])
            .await;
        state.catalog.upsert_item(item_description());
        state.catalog.upsert_cargo(cargo_description());
        let mut worker = test_worker(state, 100, Duration::from_secs(60));
        let (db_tx, mut operations) = channel(5);
        worker.db_tx = db_tx;
        let first = ::entity::inventory_changelog::ActiveModel {
            entity_id: sea_orm::Set(1),
            pocket_number: sea_orm::Set(0),
            ..Default::default()
        };
        let second = ::entity::inventory_changelog::ActiveModel {
            entity_id: sea_orm::Set(1),
            pocket_number: sea_orm::Set(1),
            ..Default::default()
        };
        worker
            .messages_changed
            .extend([first.clone(), second.clone()]);
        let sender = worker.tx();
        let insert = |row: &InventoryState, database_name| {
            sender
                .send(InventoryMessage::Insert {
                    event: None,
                    new: ListenerRow::live(row),
                    database_name,
                })
                .unwrap()
        };
        let remove = |row: &InventoryState, database_name| {
            sender
                .send(InventoryMessage::Remove {
                    event: None,
                    delete: ListenerRow::live(row),
                    database_name,
                })
                .unwrap()
        };
        insert(&raw_inventory(1), 1);
        insert(&raw_inventory(2), 1);
        let mut updated = raw_inventory(1);
        updated.pockets[0].contents.as_mut().unwrap().quantity = 7;
        sender
            .send(InventoryMessage::Update {
                event: None,
                old: ListenerRow::old(&raw_inventory(1)),
                new: ListenerRow::live(&updated),
                database_name: 2,
            })
            .unwrap();
        remove(&updated, 2);
        remove(&updated, 2);
        updated.pockets[0].contents.as_mut().unwrap().quantity = 9;
        insert(&updated, 3);
        remove(&raw_inventory(2), 1);
        while let Ok(msg) = worker.rx.try_recv() {
            worker.process_message(msg).await;
        }

        let mut observed = Vec::new();
        while let Ok(event) = notifications.try_recv() {
            let (kind, inventory) = match event {
                OutboundWebSocketMessages::InventoryInsert {
                    resolved_inventory, ..
                } => ("insert", resolved_inventory),
                OutboundWebSocketMessages::InventoryUpdate { resolved_inventory } => {
                    ("update", resolved_inventory)
                }
                OutboundWebSocketMessages::InventoryRemove { resolved_inventory } => {
                    ("remove", resolved_inventory)
                }
                _ => panic!("unexpected notification"),
            };
            observed.push((
                kind,
                inventory.entity_id,
                inventory.pockets[0].contents.as_ref().unwrap().quantity,
            ));
        }
        assert_eq!(
            observed,
            [
                ("insert", 1, 5),
                ("insert", 2, 5),
                ("update", 1, 7),
                ("remove", 1, 7),
                ("remove", 1, 7),
                ("insert", 1, 9),
                ("remove", 2, 5)
            ]
        );
        worker.flush().await;
        match operations.try_recv().unwrap() {
            InventoryDbOperation::Upsert(rows) => assert_eq!(
                rows,
                [::entity::inventory::ModelBuilder::new(updated)
                    .with_region(3)
                    .build()]
            ),
            _ => panic!("upserts must precede changelog and deletes"),
        }
        match operations.try_recv().unwrap() {
            InventoryDbOperation::UpsertChangelog(rows) => assert_eq!(rows, [first, second]),
            _ => panic!("changelog must not be coalesced"),
        }
        let mut deletes = HashMap::new();
        while let Ok(InventoryDbOperation::DeleteForRegion { ids, region }) = operations.try_recv()
        {
            deletes.insert(region, ids);
        }
        assert_eq!(deletes, HashMap::from([(1, vec![2]), (2, vec![1])]));
        assert!(worker.is_idle());
        assert!(worker.message_positions.is_empty() && worker.delete_positions.is_empty());
    }

    #[test]
    fn metadata_and_pocket_changes_are_not_ignored() {
        let original = inventory(1);
        let mut variants = vec![original.clone(); 7];
        variants[0].inventory_index += 1;
        variants[1].cargo_index += 1;
        variants[2].owner_entity_id += 1;
        variants[3].player_owner_entity_id += 1;
        variants[4].region += 1;
        variants[5].pockets[0].locked = true;
        variants[6].pockets[0].contents = None;

        for changed in variants {
            let changes = reconcile_initial_batch(
                vec![changed.clone()],
                vec![original.clone()],
                &mut HashSet::from([1]),
            );
            assert_eq!(changes, vec![changed]);
        }
    }

    #[test]
    fn batched_comparison_matches_whole_snapshot_comparison() {
        let existing = (0..200).map(inventory).collect::<Vec<_>>();
        let incoming = (20..220)
            .map(|id| {
                let mut model = inventory(id);
                if id % 3 == 0 {
                    model.pockets[0].volume += 1;
                }
                model
            })
            .collect::<Vec<_>>();

        let mut whole_snapshot = existing
            .iter()
            .cloned()
            .map(|model| (model.entity_id, model))
            .collect::<HashMap<_, _>>();
        let expected = incoming
            .iter()
            .filter(|&model| whole_snapshot.remove(&model.entity_id).as_ref() != Some(model))
            .cloned()
            .collect::<Vec<_>>();
        let expected_deletes = whole_snapshot.into_keys().collect::<HashSet<_>>();

        for batch_size in [1, 7, 100, 3_000] {
            let mut known_ids = existing.iter().map(|model| model.entity_id).collect();
            let mut changes = Vec::new();
            for batch in incoming.chunks(batch_size) {
                let batch_ids = batch
                    .iter()
                    .map(|model| model.entity_id)
                    .collect::<HashSet<_>>();
                let existing_batch = existing
                    .iter()
                    .filter(|model| batch_ids.contains(&model.entity_id))
                    .cloned()
                    .collect();
                changes.extend(reconcile_initial_batch(
                    batch.to_vec(),
                    existing_batch,
                    &mut known_ids,
                ));
            }
            assert_eq!(changes, expected);
            assert_eq!(known_ids, expected_deletes);
        }
    }

    #[test]
    fn empty_snapshot_leaves_all_existing_ids_for_deletion() {
        let mut known_ids = HashSet::from([1, 2]);
        assert!(reconcile_initial_batch(vec![], vec![], &mut known_ids).is_empty());
        assert_eq!(known_ids, HashSet::from([1, 2]));
    }
}
