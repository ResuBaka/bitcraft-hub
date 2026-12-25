use super::{
    ConnectionTiming, MAX_RECONNECT_RETRIES, connect_to_db, empire, global_usernames,
    initialize_connection_metrics, leaderboard_staff, next_reconnect_failure_count,
    reconnect_delay, run_connection_until_shutdown, shared_tables,
};
use crate::{AppState, config::Config};
use game_global_module::module_bindings::DbConnection;
use parking_lot::Mutex;
use spacetimedb_sdk::DbContext;
use std::{collections::BTreeSet, sync::Arc};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

type Names = super::worker_channel::UnboundedSender<
    super::SpacetimeUpdateMessages<game_module::module_bindings::PlayerUsernameState>,
>;

async fn previous_partitions(
    state: &AppState,
) -> Result<BTreeSet<entity::shared::Region>, sea_orm::DbErr> {
    use sea_orm::{DbBackend, FromQueryResult, Statement};
    #[derive(FromQueryResult)]
    struct Partition {
        region: entity::shared::Region,
    }
    let query = Statement::from_string(
        DbBackend::Postgres,
        "SELECT region FROM claim_state
         UNION SELECT region FROM building_nickname_state
         UNION SELECT region FROM player_username_state",
    );
    Ok(Partition::find_by_statement(query)
        .all(&state.conn)
        .await?
        .into_iter()
        .map(|p| p.region)
        .collect())
}

pub(super) fn start(
    config: &Config,
    state: AppState,
    mut db_ready: tokio::sync::watch::Receiver<bool>,
    workers: shared_tables::Workers,
    usernames: Names,
) {
    let database = config.spacetimedb.database.trim().to_owned();
    let host = config.global_spacetimedb_url();
    let token = config.spacetimedb.password.clone();
    let compression = config.spacetimedb.compression.into();
    initialize_connection_metrics(&database);
    let stop = state.shutdown.stop.clone();
    state.shutdown.clone().spawn_connection(async move {
        let mut tries = 0;
        while !stop.is_cancelled() {
            let timing = ConnectionTiming::default();
            let result = match connect_to_db(
                DbConnection::builder().with_compression(compression),
                state.clone(),
                token.clone(),
                &database,
                &host,
                timing.clone(),
                None,
            ) {
                Ok(ctx) => {
                    sync(
                        &ctx,
                        &timing,
                        &state,
                        stop.child_token(),
                        &mut db_ready,
                        &workers,
                        &usernames,
                    )
                    .await
                }
                Err(error) => Err(error.into()),
            };
            if stop.is_cancelled() {
                break;
            }
            if let Err(error) = result {
                tracing::warn!(%database, %host, %error, "Global sync failed");
            }
            tries = next_reconnect_failure_count(tries, timing.uptime());
            if tries > MAX_RECONNECT_RETRIES {
                tracing::error!(%database, %host, "Global sync exhausted its retry budget");
                break;
            }
            let wait = reconnect_delay(tries, rand::random_range(15..=45));
            tokio::select! { biased;
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(wait) => {},
            }
        }
    });
}

type SubscriptionOutcome = Arc<Mutex<Option<spacetimedb_sdk::Result<()>>>>;

fn subscribe(ctx: &DbConnection, queries: Vec<String>) -> SubscriptionOutcome {
    let outcome = Arc::new(Mutex::new(None));
    let applied = outcome.clone();
    let failed = outcome.clone();
    ctx.subscription_builder()
        .on_applied(move |_| *applied.lock() = Some(Ok(())))
        .on_error(move |_, error| *failed.lock() = Some(Err(error)))
        .subscribe(queries);
    outcome
}

async fn sync(
    ctx: &DbConnection,
    timing: &ConnectionTiming,
    state: &AppState,
    stop: CancellationToken,
    db_ready: &mut tokio::sync::watch::Receiver<bool>,
    workers: &shared_tables::Workers,
    usernames: &Names,
) -> anyhow::Result<()> {
    let drain = || run_connection_until_shutdown(ctx, ctx.run_async(), &stop);
    // The SQL read is independent of authentication and startup cache loads.
    // Do not inspect the in-memory partitions until the baseline is complete.
    let (connected, mut regions) = tokio::try_join!(
        async {
            if !super::startup::wait_for_db(db_ready, drain(), &stop).await? {
                return Ok(false);
            }
            super::startup::wait_for_identity(timing, drain(), &stop).await
        },
        async {
            tokio::select! {
                _ = stop.cancelled() => Ok::<_, anyhow::Error>(BTreeSet::new()),
                regions = previous_partitions(state) => Ok(regions?),
            }
        },
    )?;
    if !connected || stop.is_cancelled() {
        return Ok(());
    }
    // A region can have cached rows even if its last DB write failed.
    regions.extend(state.claim_state.iter().map(|row| row.region));
    regions.extend(state.building_nickname_state.iter().map(|row| row.region));
    let regions: Vec<_> = regions.into_iter().collect();
    let started = std::time::Instant::now();
    let staff = leaderboard_staff::listen(ctx, state.ranking_system.clone());
    let changes = empire::Changes::listen(ctx);
    let names = global_usernames::Directory::listen(ctx);
    let mut shared = workers.listen(ctx, &regions, state);
    let directory_outcome = subscribe(
        ctx,
        [
            "identity_role",
            "user_state",
            "user_region_state",
            "player_username_state",
        ]
        .map(|t| format!("SELECT * FROM {t}"))
        .into(),
    );
    let empire_outcome = subscribe(ctx, empire::QUERIES.iter().map(|q| q.to_string()).collect());
    let shared_outcome = subscribe(
        ctx,
        shared_tables::TABLES
            .iter()
            .chain(shared_tables::METADATA)
            .map(|t| format!("SELECT * FROM {t}"))
            .collect(),
    );

    // One writer plus one queued message bounds read-ahead. Join even on
    // disconnect: an older write must never race a replacement snapshot.
    let (tx, rx) = mpsc::channel(1);
    let driver = async {
        let mut directory_ready = false;
        let mut empire_ready = false;
        loop {
            tokio::select! { biased;
                _ = stop.cancelled() => break,
                result = ctx.advance_one_message_async() => result?,
            }
            // on_applied precedes row callbacks. Only a fully processed
            // success is a complete snapshot, including tables with no rows.
            shared.check()?;
            if shared_outcome.lock().take().transpose()?.is_some() {
                shared.finish();
                tracing::info!(
                    elapsed_ms = started.elapsed().as_millis(),
                    "Global shared tables dispatched"
                );
            }
            if directory_outcome.lock().take().transpose()?.is_some() {
                staff.finish_initial();
                names.lock().publish(usernames, &regions, true);
                directory_ready = true;
                tracing::info!(
                    elapsed_ms = started.elapsed().as_millis(),
                    "Global player directory dispatched"
                );
            } else if directory_ready {
                names.lock().publish(usernames, &regions, false);
            }
            let snapshot = empire_outcome.lock().take().transpose()?.is_some();
            empire_ready |= snapshot;
            if empire_ready {
                let batch = std::mem::take(&mut *changes.lock());
                if (snapshot || !batch.is_empty()) && tx.send((batch, snapshot)).await.is_err() {
                    break; // The writer returns the underlying error.
                }
            }
        }
        // Move tx into this future so SDK errors also close the writer.
        drop(tx);
        Ok::<(), anyhow::Error>(())
    };
    let writer = write_in_order(rx, &stop, |(batch, snapshot)| async move {
        batch.persist(&state.conn, snapshot).await?;
        if snapshot {
            tracing::info!(
                elapsed_ms = started.elapsed().as_millis(),
                "Global empire snapshot persisted"
            );
        }
        Ok(())
    });
    let (read, written) = tokio::join!(driver, writer);
    stop.cancel();
    if ctx.is_active() {
        drain().await?;
    }
    written.and(read)
}

async fn write_in_order<T, F: Future<Output = anyhow::Result<()>>>(
    mut rx: mpsc::Receiver<T>,
    stop: &CancellationToken,
    mut persist: impl FnMut(T) -> F,
) -> anyhow::Result<()> {
    while let Some(message) = rx.recv().await {
        if let Err(error) = persist(message).await {
            // Wake an idle SDK driver. Dropping rx also unblocks a full queue.
            stop.cancel();
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writer_bounds_read_ahead_and_drains_in_order_after_stop() {
        let (tx, rx) = mpsc::channel(1);
        let stop = CancellationToken::new();
        let written = Mutex::new(Vec::new());
        let captured = (&written, &stop);
        let writer = write_in_order(rx, &stop, |snapshot| async move {
            let (written, stop) = captured;
            if snapshot {
                stop.cancelled().await;
            }
            written.lock().push(snapshot);
            Ok(())
        });
        tokio::pin!(writer);
        tx.try_send(true).unwrap();
        assert!(futures::poll!(&mut writer).is_pending());
        tx.try_send(false).unwrap();
        assert!(matches!(
            tx.try_send(false),
            Err(mpsc::error::TrySendError::Full(_))
        ));
        assert!(written.lock().is_empty());
        stop.cancel();
        drop(tx);
        writer.await.unwrap();
        assert_eq!(*written.lock(), [true, false]);
    }

    #[tokio::test]
    async fn writer_failure_interrupts_connection_and_discards_later_changes() {
        let (tx, rx) = mpsc::channel(2);
        let stop = CancellationToken::new();
        tx.try_send(true).unwrap();
        tx.try_send(false).unwrap();
        let result = write_in_order(rx, &stop, |snapshot| async move {
            assert!(snapshot);
            anyhow::bail!("snapshot failed")
        })
        .await;
        assert_eq!(result.unwrap_err().to_string(), "snapshot failed");
        assert!(stop.is_cancelled());
        assert!(tx.is_closed());
    }
}
