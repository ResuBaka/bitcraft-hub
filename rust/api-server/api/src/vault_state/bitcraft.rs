use crate::AppState;
use crate::websocket::batched_worker::BatchTimer;
#[cfg(test)]
use crate::websocket::initial_sync::composite_filter;
use crate::websocket::worker_channel::UnboundedReceiver;
use crate::websocket::{SpacetimeUpdateMessages, WorkerReceiveMetrics};
use entity::vault_state_collectibles;
use game_module::module_bindings::VaultState;
use indexmap::{IndexMap, IndexSet};
use migration::sea_query;
use sea_orm::{Condition, ConnectionTrait, TransactionTrait};
use std::collections::HashSet;
use std::time::Duration;

// Two array parameters keep PostgreSQL's statement shape independent of batch
// size and entity distribution. Multi-argument unnest pairs corresponding keys.
pub(super) fn collectible_keys_filter(keys: &[(i64, i32)]) -> Condition {
    let (entities, ids): (Vec<i64>, Vec<i32>) = keys.iter().copied().unzip();
    Condition::all().add(sea_query::Expr::cust_with_values(
        r#"("entity_id", "id") IN (SELECT * FROM unnest($1::bigint[], $2::integer[]))"#,
        [sea_orm::Value::from(entities), sea_orm::Value::from(ids)],
    ))
}

pub(crate) fn start_worker_vault_state_collectibles(
    global_app_state: AppState,
    mut rx: UnboundedReceiver<SpacetimeUpdateMessages<VaultState>>,
    batch_size: usize,
    time_limit: Duration,
) {
    global_app_state.shutdown.clone().spawn_worker(async move {
        let receive_metrics = WorkerReceiveMetrics::new("vault_state");
        let mut messages = Pending::new();
        let mut messages_delete = Deletes::new();
        loop {
            let mut timer = BatchTimer::new(time_limit);

            loop {
                tokio::select! {
                    msg = rx.recv() => {
                        let Some(msg) = msg else { break; };
                        timer.start();
                        receive_metrics.record(1);
                        match msg {
                            SpacetimeUpdateMessages::Initial { data, database_name, batches } => {
                                // Older live events must not be written after the newer snapshot.
                                if let Err(error) = flush(&global_app_state.conn, &mut messages, &mut messages_delete).await {
                                    tracing::error!(%error, region = database_name, "Could not flush live writes before vault snapshot");
                                    continue;
                                }
                                if let Err(error) = super::snapshot::reconcile(
                                    &global_app_state.conn, database_name, batch_size.saturating_mul(28),
                                    crate::websocket::initial_batches::rows(data, batches),
                                ).await {
                                    tracing::error!(%error, region = database_name, "Could not reconcile initial vault collectibles");
                                }
                            }
                            SpacetimeUpdateMessages::Insert { new, database_name, .. } => {
                                queue_vault(&mut messages, &mut messages_delete, new, database_name);

                            }
                            SpacetimeUpdateMessages::Update { old, new, database_name, .. } => {
                                let removed = removed_collectibles(&old, &new);
                                for id in removed {
                                    queue_collectible_delete(&mut messages, &mut messages_delete, database_name, new.entity_id as i64, id);
                                }
                                queue_vault(&mut messages, &mut messages_delete, new, database_name);
                            }
                            SpacetimeUpdateMessages::Remove { delete, database_name, .. } => {
                                for item in delete.collectibles {
                                    queue_collectible_delete(&mut messages, &mut messages_delete, database_name, delete.entity_id as i64, item.id);
                                }

                                tracing::debug!("VaultState::Remove");
                            }
                        }
                        // Coalesce a backlog without waiting for more input.
                        // The timer and the next snapshot remain flush barriers.
                        let count = messages.len() + messages_delete.len();
                        if count >= batch_size.max(1)
                            && (rx.is_empty() || count >= 24_000 || timer.is_due()) {
                            break;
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

            if let Err(error) = flush(&global_app_state.conn, &mut messages, &mut messages_delete).await {
                tracing::error!(%error, "Could not persist vault collectibles");
            }

            // If the channel is closed and we processed the last batch, exit the outer loop
            if messages.is_empty() && messages_delete.is_empty() && rx.is_closed() && rx.is_empty()
            {
                break;
            }
        }
    });
}

async fn flush(
    db: &sea_orm::DatabaseConnection,
    messages: &mut Pending,
    deletes: &mut Deletes,
) -> Result<(), sea_orm::DbErr> {
    let rows = messages.drain(..).map(|(_, row)| row).collect::<Vec<_>>();
    let upsert =
        (!rows.is_empty()).then(|| crate::websocket::snapshot_write::vault_collectibles(&rows));
    let delete = (!deletes.is_empty()).then(|| {
        let rows = deletes.drain(..).collect::<Vec<_>>();
        sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Postgres,
            "DELETE FROM vault_state_collectibles v
             USING unnest($1::smallint[], $2::bigint[], $3::integer[]) d(region, entity_id, id)
             WHERE v.region = d.region AND v.entity_id = d.entity_id AND v.id = d.id",
            [
                rows.iter().map(|r| r.0).collect::<Vec<_>>().into(),
                rows.iter().map(|r| r.1).collect::<Vec<_>>().into(),
                rows.iter().map(|r| r.2).collect::<Vec<_>>().into(),
            ],
        )
    });
    match (upsert, delete) {
        (Some(a), Some(b)) => {
            let tx = db.begin().await?;
            tx.execute_raw(a).await?;
            tx.execute_raw(b).await?;
            tx.commit().await?;
        }
        (Some(stmt), None) | (None, Some(stmt)) => {
            db.execute_raw(stmt).await?;
        }
        (None, None) => {}
    }
    Ok(())
}

type CollectibleDelete = (entity::shared::Region, i64, i32);
type Deletes = IndexSet<CollectibleDelete>;
type Pending = IndexMap<(i64, i32), vault_state_collectibles::Model>;

fn queue_vault(
    messages: &mut Pending,
    deletes: &mut Deletes,
    vault: VaultState,
    region: entity::shared::Region,
) {
    for row in vault.collectibles {
        queue_collectible(
            messages,
            deletes,
            vault_state_collectibles::Model {
                entity_id: vault.entity_id as i64,
                id: row.id,
                activated: row.activated,
                count: row.count,
                region,
            },
        );
    }
}

fn queue_collectible(
    messages: &mut Pending,
    deletes: &mut Deletes,
    model: vault_state_collectibles::Model,
) {
    deletes.swap_remove(&(model.region, model.entity_id, model.id));
    messages.insert((model.entity_id, model.id), model);
}

fn queue_collectible_delete(
    messages: &mut Pending,
    deletes: &mut Deletes,
    region: entity::shared::Region,
    entity_id: i64,
    id: i32,
) {
    if messages
        .get(&(entity_id, id))
        .is_some_and(|row| row.region == region)
    {
        messages.swap_remove(&(entity_id, id));
    }
    deletes.insert((region, entity_id, id));
}

fn removed_collectibles(old: &VaultState, new: &VaultState) -> Vec<i32> {
    let new_ids = new
        .collectibles
        .iter()
        .map(|value| value.id)
        .collect::<HashSet<_>>();
    old.collectibles
        .iter()
        .filter(|value| !new_ids.contains(&value.id))
        .map(|value| value.id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use game_module::module_bindings::VaultCollectible;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    #[test]
    fn collectible_filter_has_fixed_sql_and_paired_array_parameters() {
        use sea_orm::{DbBackend, QueryTrait};
        let query = |keys: &[(i64, i32)]| {
            vault_state_collectibles::Entity::find()
                .filter(vault_state_collectibles::Column::Region.eq(7_i16))
                .filter(collectible_keys_filter(keys))
                .build(DbBackend::Postgres)
        };
        let one = query(&[(1, 10)]);
        let many = query(&[(1, 10), (2, 20), (1, 11)]);
        assert_eq!(one.sql, many.sql);
        assert!(many.sql.contains("unnest($2::bigint[], $3::integer[])"));
        let values = many.values.unwrap().0;
        assert_eq!(values.len(), 3);
        assert_eq!(values[1], sea_orm::Value::from(vec![1_i64, 2, 1]));
        assert_eq!(values[2], sea_orm::Value::from(vec![10_i32, 20, 11]));

        let keys: Vec<_> = (0..3000).map(|id| (i64::from(id), id)).collect();
        let old = vault_state_collectibles::Entity::find()
            .filter(vault_state_collectibles::Column::Region.eq(7_i16))
            .filter(composite_filter(
                vault_state_collectibles::Column::EntityId,
                vault_state_collectibles::Column::Id,
                &keys,
            ))
            .build(DbBackend::Postgres);
        let fixed = query(&keys);
        assert_eq!(old.values.as_ref().unwrap().0.len(), 6001);
        assert_eq!(fixed.values.as_ref().unwrap().0.len(), 3);
        println!(
            "3000 distinct-entity keys: old {} parameters/{} SQL bytes; fixed {} parameters/{} SQL bytes",
            old.values.unwrap().0.len(),
            old.sql.len(),
            fixed.values.unwrap().0.len(),
            fixed.sql.len()
        );
    }

    fn model(entity_id: i64, id: i32, count: i32) -> vault_state_collectibles::Model {
        vault_state_collectibles::Model {
            entity_id,
            id,
            activated: true,
            count,
            region: 7,
        }
    }

    #[tokio::test]
    #[ignore = "requires VAULT_TEST_DATABASE_URL; uses a temporary table"]
    async fn vault_burst_commits_moved_rows_and_paired_deletes_together() -> anyhow::Result<()> {
        use sea_orm::{ConnectOptions, Database, sqlx};
        let mut opts = ConnectOptions::new(std::env::var("VAULT_TEST_DATABASE_URL")?);
        opts.max_connections(1).set_schema_search_path("pg_temp");
        let db = Database::connect(opts).await?;
        db.execute_unprepared(
            "CREATE TEMP TABLE vault_state_collectibles (
            entity_id bigint, id int, activated boolean, count int, region smallint,
            PRIMARY KEY(entity_id,id));
            INSERT INTO vault_state_collectibles VALUES
            (1,10,true,1,8),(2,11,true,1,7),(2,10,true,1,7),(3,11,true,1,8)",
        )
        .await?;
        let mut rows = Pending::new();
        let mut deletes = Deletes::from([(8, 1, 10), (7, 2, 11), (8, 2, 10), (7, 3, 11)]);
        queue_collectible(&mut rows, &mut deletes, model(1, 10, 3));
        flush(&db, &mut rows, &mut deletes).await?;
        assert!(rows.is_empty() && deletes.is_empty());
        let saved = sqlx::query_as::<_, (i64, i32, i32, i16)>(
            "SELECT entity_id,id,count,region FROM vault_state_collectibles ORDER BY entity_id,id",
        )
        .fetch_all(db.get_postgres_connection_pool())
        .await?;
        assert_eq!(saved, [(1, 10, 3, 7), (2, 10, 1, 7), (3, 11, 1, 8)]);
        let mut batch: Vec<_> = (0..256).map(|id| model(5, id, 1)).collect();
        let write = crate::websocket::snapshot_write::vault_collectibles;
        assert_eq!(db.execute_raw(write(&batch)).await?.rows_affected(), 256);
        assert_eq!(db.execute_raw(write(&batch)).await?.rows_affected(), 0);
        batch[0].region = 8;
        batch[1].activated = false;
        batch[2].count = 9;
        assert_eq!(db.execute_raw(write(&batch)).await?.rows_affected(), 3);
        Ok(())
    }

    #[test]
    fn live_upserts_keep_multiple_collectibles_for_the_same_vault() {
        let mut messages = Pending::new();
        let mut deletes = Deletes::new();
        queue_collectible(&mut messages, &mut deletes, model(1, 10, 1));
        queue_collectible(&mut messages, &mut deletes, model(1, 11, 1));
        queue_collectible(&mut messages, &mut deletes, model(1, 10, 5));
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[&(1, 10)], model(1, 10, 5));
        assert_eq!(messages[&(1, 11)], model(1, 11, 1));
    }

    #[test]
    fn deleting_one_collectible_keeps_other_collectibles_and_vaults() {
        let mut messages = Pending::new();
        let mut deletes = Deletes::new();
        for (entity, id) in [(1, 10), (1, 11), (2, 10)] {
            queue_collectible(&mut messages, &mut deletes, model(entity, id, 1));
        }
        queue_collectible_delete(&mut messages, &mut deletes, 7, 1, 10);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[&(1, 11)], model(1, 11, 1));
        assert_eq!(messages[&(2, 10)], model(2, 10, 1));
        assert_eq!(deletes, Deletes::from([(7, 1, 10)]));
        queue_collectible_delete(&mut messages, &mut deletes, 7, 1, 10);
        assert_eq!(deletes.len(), 1);
        queue_collectible(&mut messages, &mut deletes, model(1, 10, 2));
        assert!(deletes.is_empty());
        assert_eq!(messages.len(), 3);
    }

    #[test]
    fn upserts_do_not_cancel_deletes_for_another_region() {
        let mut messages = Pending::new();
        let mut deletes = Deletes::from([(8, 1, 10)]);
        queue_collectible(&mut messages, &mut deletes, model(1, 10, 1));
        assert_eq!(deletes, Deletes::from([(8, 1, 10)]));
        queue_collectible_delete(&mut messages, &mut deletes, 8, 1, 10);
        assert_eq!(messages[&(1, 10)], model(1, 10, 1));
    }

    #[test]
    fn updates_detect_collectibles_removed_from_a_vault_including_empty_vaults() {
        let old = VaultState {
            entity_id: 1,
            collectibles: vec![
                VaultCollectible {
                    id: 10,
                    activated: true,
                    count: 1,
                },
                VaultCollectible {
                    id: 11,
                    activated: true,
                    count: 2,
                },
            ],
        };
        let mut new = old.clone();
        new.collectibles.remove(0);
        assert_eq!(removed_collectibles(&old, &new), [10]);
        new.collectibles[0].count = 3;
        assert_eq!(removed_collectibles(&old, &new), [10]);
        new.collectibles.clear();
        assert_eq!(removed_collectibles(&old, &new), [10, 11]);
    }
}
