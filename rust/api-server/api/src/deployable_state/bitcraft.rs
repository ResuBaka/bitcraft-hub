use crate::AppState;
use crate::websocket::batched_worker::BatchTimer;
use crate::websocket::initial_sync::bigint_keys_filter;
use crate::websocket::snapshot_write::{Writer, deployables};
use crate::websocket::worker_channel::UnboundedReceiver;
use crate::websocket::{SpacetimeUpdateMessages, WorkerReceiveMetrics};
use entity::deployable_state;
use game_module::module_bindings::DeployableStateV2;
use sea_orm::{EntityTrait, QueryFilter};
use std::time::Duration;

pub(crate) fn start_worker_deployable_state(
    global_app_state: AppState,
    mut rx: UnboundedReceiver<SpacetimeUpdateMessages<DeployableStateV2>>,
    batch_size: usize,
    time_limit: Duration,
) {
    global_app_state.shutdown.clone().spawn_worker(async move {
        let receive_metrics = WorkerReceiveMetrics::new("deployable_state_v2");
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
                            SpacetimeUpdateMessages::Initial { data, database_name, .. } => {
                                insert_multiple_deployable_state(&global_app_state, &mut messages).await;
                                if !messages_delete.is_empty()
                                    && let Err(error) = deployable_state::Entity::delete_many()
                                        .filter(bigint_keys_filter(deployable_state::Column::EntityId, &messages_delete))
                                        .exec(&global_app_state.conn).await {
                                    tracing::error!(%error, "Could not flush deployable deletes before initial sync");
                                }
                                messages_delete.clear();
                                let incoming = data.into_iter().map(|value| deployable_state::ModelBuilder::new(value).with_region(database_name).build());
                                if let Err(error) = crate::websocket::initial_sync::reconcile::<deployable_state::Entity, _, _, _, _, _>(
                                    &global_app_state.conn,
                                    deployable_state::Column::Region,
                                    database_name,
                                    crate::websocket::snapshot_write::deployable_writer(),
                                    batch_size,
                                    incoming,
                                    |model| model.entity_id,
                                    |ids| bigint_keys_filter(deployable_state::Column::EntityId, ids),
                                    |model, _| global_app_state.cache_deployable(model),
                                ).await {
                                    tracing::error!(%error, region = database_name, "Could not reconcile initial deployables");
                                }
                            }
                            SpacetimeUpdateMessages::Insert { new, database_name, .. }
                            | SpacetimeUpdateMessages::Update { new, database_name, .. } => {
                                let model: ::entity::deployable_state::Model = ::entity::deployable_state::ModelBuilder::new(new).with_region(database_name).build();
                                global_app_state.cache_deployable(&model);
                                if let Some(index) = messages_delete.iter().position(|value| *value == model.entity_id) {
                                    messages_delete.remove(index);
                                }
                                if let Some(index) = messages.iter().position(|value| value.entity_id == model.entity_id) {
                                    messages.remove(index);
                                }
                                messages.push(model);
                                if messages.len() >= batch_size {
                                    break;
                                }
                            }
                            SpacetimeUpdateMessages::Remove { delete, database_name, .. } => {
                                let model: ::entity::deployable_state::Model = ::entity::deployable_state::ModelBuilder::new(delete).with_region(database_name).build();
                                global_app_state.deployable_state.remove(&model.entity_id);
                                let id = model.entity_id;

                                if let Some(index) = messages.iter().position(|value| value.entity_id == id) {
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

            insert_multiple_deployable_state(&global_app_state, &mut messages).await;

            if !messages_delete.is_empty() {
                tracing::debug!("DeployableStateV2::Remove");
                for chunk_ids in messages_delete.chunks(1000) {
                    if let Err(error) = ::entity::deployable_state::Entity::delete_many()
                        .filter(bigint_keys_filter(deployable_state::Column::EntityId, chunk_ids))
                        .exec(&global_app_state.conn)
                        .await
                    {
                        let chunk_ids_str: Vec<String> =
                            chunk_ids.iter().map(|id| id.to_string()).collect();
                        tracing::error!(
                            DeployableStateV2 = chunk_ids_str.join(","),
                            error = error.to_string(),
                            "Could not delete DeployableStateV2"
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

async fn insert_multiple_deployable_state(
    global_app_state: &AppState,
    messages: &mut Vec<deployable_state::Model>,
) {
    // Keep a live flush atomic even when the nickname payload is large.
    if let Err(err) = Writer::<deployable_state::Entity>::Fixed(deployables)
        .write(&global_app_state.conn, messages)
        .await
    {
        tracing::error!("Error inserting deployable_state: {}", err)
    }
}
