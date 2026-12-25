use crate::AppState;
use crate::catalog::{Rows, reuse};
use crate::websocket::batched_worker::BatchTimer;
use crate::websocket::initial_sync::{flush_before_snapshot, reconcile_global};
use crate::websocket::snapshot_write::{Writer, items};
use crate::websocket::worker_channel::UnboundedReceiver;
use crate::websocket::{SpacetimeUpdateMessages, WorkerReceiveMetrics};
use entity::item_desc;
use game_module::module_bindings::ItemDesc;
use migration::sea_query;
use sea_orm::{ColumnTrait, EntityTrait, IntoActiveModel, QueryFilter};
use std::time::Duration;

pub(crate) fn start_worker_item_desc(
    global_app_state: AppState,
    mut rx: UnboundedReceiver<SpacetimeUpdateMessages<ItemDesc>>,
    batch_size: usize,
    time_limit: Duration,
) {
    global_app_state.shutdown.clone().spawn_worker(async move {
        let receive_metrics = WorkerReceiveMetrics::new("item_desc");
        let on_conflict = sea_query::OnConflict::column(item_desc::Column::Id)
            .update_columns([
                item_desc::Column::Name,
                item_desc::Column::Description,
                item_desc::Column::Volume,
                item_desc::Column::Durability,
                item_desc::Column::ConvertToOnDurabilityZero,
                item_desc::Column::SecondaryKnowledgeId,
                item_desc::Column::ModelAssetName,
                item_desc::Column::IconAssetName,
                item_desc::Column::Tier,
                item_desc::Column::Tag,
                item_desc::Column::Rarity,
                item_desc::Column::CompendiumEntry,
                item_desc::Column::ItemListId,
            ])
            .to_owned();

        let mut messages = Vec::new();
        let mut messages_delete = Vec::new();
        loop {
            let mut timer = BatchTimer::new(time_limit);

            loop {
                tokio::select! {
                    msg = rx.recv() => {
                        let Some(msg) = msg else { break; };
                        timer.start();
                        receive_metrics.record(1);
                        match msg {
                            SpacetimeUpdateMessages::Initial { data, .. } => {
                                let filter = |keys: &[i32]| crate::websocket::initial_sync::integer_keys_filter(item_desc::Column::Id, keys);
                                if let Err(error) = flush_before_snapshot::<item_desc::Entity, _>(
                                    &global_app_state.conn, &on_conflict, &mut messages, &mut messages_delete, filter,
                                ).await {
                                    tracing::error!(%error, "Could not flush item_desc before snapshot");
                                    continue;
                                }
                                let current = global_app_state.catalog.snapshot();
                                let mut next = Rows::with_capacity(data.len());
                                match reconcile_global::<item_desc::Entity, _, _, _, _, _>(
                                    &global_app_state.conn, Writer::Fixed(items), batch_size,
                                    data.into_iter().map(Into::into), |model| model.id, filter,
                                    |model, _| { next.insert(model.id, reuse(&current.items, model.id, model)); },
                                ).await {
                                    Ok(()) => global_app_state.catalog.replace_items(next),
                                    Err(error) => tracing::error!(%error, "Could not reconcile item_desc snapshot"),
                                }
                            }
                            SpacetimeUpdateMessages::Insert { new, .. } | SpacetimeUpdateMessages::Update { new, .. } => {
                                let model: ::entity::item_desc::Model = new.into();
                                global_app_state.catalog.upsert_item(model.clone());
                                if let Some(index) = messages_delete.iter().position(|value| *value == model.id) {
                                    messages_delete.remove(index);
                                }
                                messages.push(model.into_active_model());
                                if messages.len() >= batch_size {
                                    break;
                                }
                            }
                            SpacetimeUpdateMessages::Remove { delete,.. } => {
                                let model: ::entity::item_desc::Model = delete.into();
                                let id = model.id;
                                global_app_state.catalog.remove_item(id);
                                if let Some(index) = messages.iter().position(|value| value.id.as_ref() == &model.id) {
                                    messages.remove(index);
                                }
                                messages_delete.push(id);
                                if messages_delete.len() >= batch_size {
                                    break;
                                }
                            }
                        }
                    }
                    _ = timer.elapsed() => {
                        // Time limit reached
                        break;
                    }
                    else => {
                        // Channel closed and no more messages
                        break;
                    }
                }
            }

            if !messages.is_empty() {
                //tracing::info!("Processing {} messages in batch", messages.len());
                insert_multiple_item_desc(&global_app_state, &on_conflict, &mut messages).await;

                // Your batch processing logic here
            }

            if !messages_delete.is_empty() {
                tracing::debug!("ItemDesc::Remove");
                for chunk_ids in messages_delete.chunks(1000) {
                    let chunk_ids = chunk_ids.to_vec();
                    if let Err(error) = ::entity::item_desc::Entity::delete_many()
                        .filter(::entity::item_desc::Column::Id.is_in(chunk_ids.clone()))
                        .exec(&global_app_state.conn)
                        .await
                    {
                        let chunk_ids_str: Vec<String> =
                            chunk_ids.iter().map(|id| id.to_string()).collect();
                        tracing::error!(
                            ItemDesc = chunk_ids_str.join(","),
                            error = error.to_string(),
                            "Could not delete ItemDesc"
                        );
                    }
                }
                messages_delete.clear();
            }

            // If the channel is closed and we processed the last batch, exit the outer loop
            if messages.is_empty() && messages_delete.is_empty() && rx.is_closed() && rx.is_empty()
            {
                break;
            }
        }
    });
}

async fn insert_multiple_item_desc(
    global_app_state: &AppState,
    on_conflict: &sea_query::OnConflict,
    messages: &mut Vec<::entity::item_desc::ActiveModel>,
) {
    let insert = ::entity::item_desc::Entity::insert_many(messages.iter().cloned())
        .on_conflict(on_conflict.clone())
        .exec(&global_app_state.conn)
        .await;

    if let Err(err) = insert {
        tracing::error!("Error inserting ItemDesc: {}", err)
    }

    messages.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use game_module::module_bindings::Rarity;
    use sea_orm::{DbBackend, DbErr, MockDatabase, MockExecResult};
    use std::sync::Arc;

    fn item(id: i32) -> ItemDesc {
        ItemDesc {
            id,
            name: format!("item-{id}"),
            description: String::new(),
            volume: 1,
            durability: 100,
            convert_to_on_durability_zero: 0,
            secondary_knowledge_id: 0,
            model_asset_name: String::new(),
            icon_asset_name: String::new(),
            tier: 1,
            tag: "tool".into(),
            rarity: Rarity::Common,
            compendium_entry: false,
            item_list_id: 0,
            cannot_list_on_marketplace: false,
        }
    }

    #[tokio::test]
    async fn only_successful_full_snapshots_replace_the_catalog() {
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([Vec::<item_desc::Model>::new(), vec![]])
            .append_exec_results([MockExecResult::default()])
            .append_exec_errors([DbErr::Custom("failed snapshot upsert".into())])
            .into_connection();
        let (out, _) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(db, out, Default::default());
        state.catalog.upsert_item(item(1).into());
        state.catalog.upsert_item(item(9).into());
        let before = state.catalog.snapshot();
        let (tx, rx) = crate::websocket::worker_channel::shutdown_channel(&state.shutdown);
        start_worker_item_desc(state.clone(), rx, 100, Duration::from_secs(10));
        for data in [vec![item(1), item(2)], vec![item(3)]] {
            tx.send(SpacetimeUpdateMessages::Initial {
                database_name: 7,
                data,
                batches: None,
            })
            .unwrap();
        }
        state.shutdown.drain().await;
        let after = state.catalog.snapshot();
        assert_eq!(after.items.len(), 2);
        assert!(Arc::ptr_eq(&before.items[&1], &after.items[&1]));
        assert_eq!(after.items[&2].name, "item-2");
        assert!(before.items.contains_key(&9));
    }
}
