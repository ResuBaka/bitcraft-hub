//! Pipeline regional WebSocket handshakes ahead of active initial snapshots.
use std::{future::Future, sync::Arc};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

/// Drive the connected SDK while the PostgreSQL baseline is loading. Only an
/// explicit success opens subscriptions, including for later reconnects.
pub(super) async fn wait_for_db(
    ready: &mut tokio::sync::watch::Receiver<bool>,
    connection: impl Future<Output = anyhow::Result<()>>,
    stop: &CancellationToken,
) -> anyhow::Result<bool> {
    tokio::pin!(connection);
    tokio::select! { biased;
        _ = stop.cancelled() => {}
        result = ready.wait_for(|loaded| *loaded) => {
            if result.is_ok() {
                return Ok(true);
            }
        }
        result = &mut connection => {
            result?;
            anyhow::ensure!(stop.is_cancelled(), "Connection ended while loading app state");
            return Ok(false);
        }
    }
    // Shutdown or loader failure: disconnect and drain without subscribing.
    stop.cancel();
    connection.await?;
    Ok(false)
}

/// Drive the SDK until the server confirms the identity. A failed attempt
/// must never reach listener registration, which resets the regional caches.
pub(super) async fn wait_for_identity(
    timing: &super::ConnectionTiming,
    connection: impl Future<Output = anyhow::Result<()>>,
    stop: &CancellationToken,
) -> anyhow::Result<bool> {
    tokio::select! { biased;
        result = connection => {
            result?;
            anyhow::ensure!(stop.is_cancelled(), "Connection ended before authentication");
            Ok(false)
        }
        _ = timing.wait_connected() => Ok(true),
    }
}

pub(super) async fn wait_previous(
    previous: Option<tokio::sync::oneshot::Receiver<()>>,
    stop: &CancellationToken,
) -> bool {
    if let Some(previous) = previous {
        tokio::select! { biased;
            _ = stop.cancelled() => return false,
            _ = previous => {}
        }
    }
    !stop.is_cancelled()
}

pub(super) async fn acquire(
    gate: &Arc<Semaphore>,
    stop: &CancellationToken,
) -> Option<OwnedSemaphorePermit> {
    tokio::select! { biased;
        _ = stop.cancelled() => None,
        permit = gate.clone().acquire_owned() => permit.ok(),
    }
}

pub(super) async fn admit_snapshot(
    handshake: OwnedSemaphorePermit,
    snapshots: &Arc<Semaphore>,
    stop: &CancellationToken,
) -> Option<Arc<OwnedSemaphorePermit>> {
    // Keep the handshake slot while waiting: otherwise every later region
    // could open an idle socket behind one slow snapshot.
    let snapshot = acquire(snapshots, stop).await;
    drop(handshake);
    snapshot.map(Arc::new)
}

/// The driver owns one reference through subscription readiness (or disconnect).
/// The SDK's apply_update dispatches on_applied and owned initial rows synchronously
/// in the same poll of run_async. This select therefore cannot release the driver
/// reference between callbacks, regardless of their order. A table listener can
/// upgrade a weak reference for the queued work without pinning a slot if absent.
pub(super) async fn run<F, R>(
    connection: F,
    ready: R,
    stop: &CancellationToken,
    permit: Arc<OwnedSemaphorePermit>,
) -> anyhow::Result<()>
where
    F: Future<Output = anyhow::Result<()>>,
    R: Future<Output = anyhow::Result<super::OptionalSubscriptions>>,
{
    tokio::pin!(connection);
    tokio::select! {
        result = &mut connection => {
            result?;
            anyhow::ensure!(stop.is_cancelled(), "Connection ended before its initial subscription applied");
            Ok(())
        }
        result = ready => {
            match result {
                Ok(mut optional) => {
                    drop(permit);
                    // Pending features share the SDK driver's lifetime, never
                    // the startup slot. Disconnect drops all pending callbacks.
                    tokio::select! {
                        result = &mut connection => result,
                        _ = optional.finish() => connection.await,
                    }
                }
                Err(error) => {
                    // Continue driving the *same* SDK runner to disconnect; do
                    // not leave a failed subscription running alongside a retry.
                    stop.cancel();
                    if let Err(disconnect_error) = connection.await {
                        tracing::warn!(%disconnect_error, "Failed to close connection after initial subscription error");
                    }
                    Err(error)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::websocket::{SpacetimeUpdateMessages as Msg, initial_batches, worker_channel};
    use tokio::sync::oneshot;
    use tokio::time::Duration;

    #[tokio::test]
    async fn preconnected_sockets_are_driven_but_wait_for_the_database_baseline() {
        let (loader, mut ready) = tokio::sync::watch::channel(false);
        let mut reconnect = ready.clone();
        let stop = CancellationToken::new();
        let (connected, handshake) = oneshot::channel();
        let driver = async {
            connected.send(()).unwrap();
            std::future::pending().await
        };
        let waiting = wait_for_db(&mut ready, driver, &stop);
        tokio::pin!(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        handshake.await.unwrap();
        loader.send(true).unwrap();
        assert!(waiting.await.unwrap());
        drop(loader);
        assert!(
            wait_for_db(&mut reconnect, std::future::pending(), &stop)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn failed_or_pending_identity_never_opens_the_snapshot_gate() {
        let timing = super::super::ConnectionTiming::default();
        let stop = CancellationToken::new();
        let attempt = wait_for_identity(&timing, std::future::pending(), &stop);
        tokio::pin!(attempt);
        assert!(futures::poll!(attempt.as_mut()).is_pending());
        assert!(
            wait_for_identity(&timing, async { Ok(()) }, &stop)
                .await
                .is_err()
        );
        timing.connected();
        assert!(attempt.await.unwrap());
    }

    #[tokio::test]
    async fn failed_baseline_drains_waiting_socket_without_subscribing() {
        let (loader, mut ready) = tokio::sync::watch::channel(false);
        let stop = CancellationToken::new();
        let driver = async {
            stop.cancelled().await;
            Ok(())
        };
        let waiting = wait_for_db(&mut ready, driver, &stop);
        tokio::pin!(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        drop(loader);
        assert!(!waiting.await.unwrap());
        assert!(stop.is_cancelled());
    }

    #[tokio::test]
    async fn initial_connections_wait_for_the_previous_configured_database() {
        let stop = CancellationToken::new();
        assert!(wait_previous(None, &stop).await);
        let (completed, previous) = oneshot::channel();
        let waiting = wait_previous(Some(previous), &stop);
        tokio::pin!(waiting);
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        completed.send(()).unwrap();
        assert!(waiting.await);

        let (exhausted, previous) = oneshot::channel();
        drop(exhausted);
        assert!(wait_previous(Some(previous), &stop).await);
        let (_pending, previous) = oneshot::channel();
        stop.cancel();
        assert!(!wait_previous(Some(previous), &stop).await);
    }

    #[tokio::test]
    async fn preconnect_one_region_while_previous_snapshot_is_loading() {
        let handshakes = Arc::new(Semaphore::new(1));
        let snapshots = Arc::new(Semaphore::new(1));
        let stop = CancellationToken::new();
        let first = acquire(&handshakes, &stop).await.unwrap();
        let loading = admit_snapshot(first, &snapshots, &stop).await.unwrap();
        let second = acquire(&handshakes, &stop).await.unwrap();
        let pending = admit_snapshot(second, &snapshots, &stop);
        tokio::pin!(pending);
        assert!(futures::poll!(pending.as_mut()).is_pending());
        assert!(
            handshakes.try_acquire().is_err(),
            "third handshake must wait"
        );
        drop(loading);
        let permit = match futures::poll!(pending.as_mut()) {
            std::task::Poll::Ready(Some(permit)) => permit,
            _ => panic!("startup must not add a delay after the slot is released"),
        };
        assert!(snapshots.try_acquire().is_err());
        assert_eq!(handshakes.available_permits(), 1);
        drop(permit);
        assert_eq!(snapshots.available_permits(), 1);
    }

    #[tokio::test]
    async fn pending_optional_snapshot_releases_slot_while_connection_keeps_running() {
        let gate = Arc::new(Semaphore::new(1));
        let permit = Arc::new(gate.clone().acquire_owned().await.unwrap());
        let listener = Arc::downgrade(&permit);
        let (applied, ready) = oneshot::channel();
        let (disconnected, finished) = oneshot::channel();
        let mut optional = super::super::OptionalSubscriptions::default();
        let pending = optional.pending(14, "presets", || panic!("never applied"));
        let stop = CancellationToken::new();
        let task = tokio::spawn(async move {
            run(
                async {
                    finished.await?;
                    Ok(())
                },
                async {
                    ready.await?;
                    Ok(optional)
                },
                &stop,
                permit,
            )
            .await
            .unwrap();
        });
        assert!(gate.try_acquire().is_err());
        applied.send(()).unwrap();
        let next = tokio::time::timeout(Duration::from_secs(1), gate.clone().acquire_owned())
            .await
            .unwrap()
            .unwrap();
        assert!(listener.upgrade().is_none());
        assert!(
            !task.is_finished(),
            "startup must not wait for the established connection to end"
        );
        disconnected.send(()).unwrap();
        task.await.unwrap();
        assert!(pending.is_closed());
        drop(next);
    }

    #[tokio::test]
    async fn queued_snapshot_holds_slot_through_processing_in_either_callback_order() {
        let gate = Arc::new(Semaphore::new(1));
        for (applied_first, rows) in [(true, vec![1, 2]), (false, vec![])] {
            let permit = Arc::new(gate.clone().try_acquire_owned().unwrap());
            let listener = Arc::downgrade(&permit);
            let (tx, mut rx) = worker_channel::unbounded_channel();
            let (applied, ready) = oneshot::channel();
            let (live, update) = oneshot::channel();
            let stop = CancellationToken::new();
            let driver = async {
                let enqueue = || {
                    initial_batches::send_admitted(
                        "test",
                        &tx,
                        rows.clone(),
                        7,
                        listener.upgrade().unwrap(),
                    );
                };
                if !applied_first {
                    enqueue();
                }
                applied.send(()).unwrap();
                if applied_first {
                    enqueue();
                }
                update.await?;
                tx.send(Msg::Insert {
                    event: None,
                    new: 3,
                    database_name: 7,
                })
                .unwrap();
                stop.cancelled().await;
                Ok(())
            };
            let connection = run(
                driver,
                async {
                    ready.await?;
                    Ok(Default::default())
                },
                &stop,
                permit,
            );
            tokio::pin!(connection);
            assert!(futures::poll!(connection.as_mut()).is_pending());
            live.send(()).unwrap();
            assert!(futures::poll!(connection.as_mut()).is_pending());
            assert_eq!(gate.available_permits(), 0);

            // Stopping producers must not wait on a worker that drains after sealing.
            stop.cancel();
            connection.await.unwrap();
            assert_eq!(gate.available_permits(), 0);
            let Msg::Initial { data, batches, .. } = rx.try_recv().unwrap() else {
                panic!("expected initial before live update");
            };
            let processing = batches.unwrap().start_processing();
            assert_eq!(data, rows);
            drop(data);
            assert!(matches!(rx.try_recv(), Ok(Msg::Insert { new: 3, .. })));
            assert!(
                gate.try_acquire().is_err(),
                "reconciliation still in progress"
            );
            drop(processing);
            assert_eq!(gate.available_permits(), 1);
        }
    }

    #[tokio::test]
    async fn failed_subscription_drains_before_releasing_slot_for_other_regions() {
        let gate = Arc::new(Semaphore::new(1));
        let permit = Arc::new(gate.clone().acquire_owned().await.unwrap());
        let stop = CancellationToken::new();
        let mut drained = false;
        let error = run(
            async {
                stop.cancelled().await;
                assert!(gate.try_acquire().is_err());
                drained = true;
                Ok(())
            },
            async { anyhow::bail!("subscription rejected") },
            &stop,
            permit,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("subscription rejected"));
        assert!(drained);
        assert_eq!(gate.available_permits(), 1);
    }

    #[tokio::test]
    async fn early_disconnect_is_not_initial_success() {
        let gate = Arc::new(Semaphore::new(1));
        let permit = Arc::new(gate.clone().acquire_owned().await.unwrap());
        let stop = CancellationToken::new();
        assert!(
            run(async { Ok(()) }, std::future::pending(), &stop, permit)
                .await
                .is_err()
        );
        assert_eq!(gate.available_permits(), 1);
    }

    #[tokio::test]
    async fn sdk_driver_is_polled_while_waiting_for_its_callback() {
        let gate = Arc::new(Semaphore::new(1));
        let permit = Arc::new(gate.clone().acquire_owned().await.unwrap());
        let stop = CancellationToken::new();
        let (applied, ready) = oneshot::channel();
        let driven = std::cell::Cell::new(false);
        let driver = async {
            driven.set(true);
            applied.send(()).unwrap();
            stop.cancelled().await;
            Ok(())
        };
        let connection = run(
            driver,
            async {
                ready.await?;
                Ok(Default::default())
            },
            &stop,
            permit,
        );
        tokio::pin!(connection);
        assert!(futures::poll!(connection.as_mut()).is_pending());
        // run's select may have polled readiness before the driver sent it.
        assert!(futures::poll!(connection.as_mut()).is_pending());
        assert_eq!(gate.available_permits(), 1);
        stop.cancel();
        connection.await.unwrap();
        assert!(driven.get());
    }

    #[tokio::test]
    async fn shutdown_releases_handshake_while_waiting_for_snapshot() {
        let handshakes = Arc::new(Semaphore::new(1));
        let gate = Arc::new(Semaphore::new(1));
        let previous = gate.clone().acquire_owned().await.unwrap();
        let stop = CancellationToken::new();
        let handshake = acquire(&handshakes, &stop).await.unwrap();
        let pending = admit_snapshot(handshake, &gate, &stop);
        tokio::pin!(pending);
        assert!(futures::poll!(pending.as_mut()).is_pending());
        stop.cancel();
        assert!(pending.await.is_none());
        assert_eq!(handshakes.available_permits(), 1);
        drop(previous);

        assert!(acquire(&gate, &stop).await.is_none());
        assert_eq!(gate.available_permits(), 1);
    }

    #[tokio::test]
    async fn shutdown_before_initial_callback_drains_without_reporting_failure() {
        let gate = Arc::new(Semaphore::new(1));
        let permit = Arc::new(gate.clone().acquire_owned().await.unwrap());
        let stop = CancellationToken::new();
        stop.cancel();
        run(async { Ok(()) }, std::future::pending(), &stop, permit)
            .await
            .unwrap();
    }
}
