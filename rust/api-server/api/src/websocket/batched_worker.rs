use super::WorkerReceiveMetrics;
use super::worker_channel::{UnboundedReceiver, UnboundedSender};
use std::future::Future;
use std::pin::Pin;
use tokio::time::Duration;
use tokio::time::{Instant, Sleep, sleep_until};

const BURST_ROWS: usize = 32;
const BURST_IDLE: Duration = Duration::from_millis(75);

/// Event writers consume either a bounded Tokio queue or a shutdown-aware worker queue.
pub(crate) trait DbBatchInput<T> {
    fn collect_ready(
        &mut self,
        batch: &mut Vec<T>,
        limit: usize,
    ) -> impl Future<Output = usize> + Send;
}

impl<T: Send + 'static> DbBatchInput<T> for UnboundedReceiver<T> {
    async fn collect_ready(&mut self, batch: &mut Vec<T>, limit: usize) -> usize {
        self.recv_many(batch, limit).await
    }
}

impl<T: Send> DbBatchInput<T> for tokio::sync::mpsc::Receiver<T> {
    async fn collect_ready(&mut self, batch: &mut Vec<T>, limit: usize) -> usize {
        self.recv_many(batch, limit).await
    }
}

/// Drain ready rows, then collect until the first batch's deadline, size cap,
/// or end of input. An idle writer has no timer.
pub(crate) async fn collect_db_batch<T>(
    rx: &mut impl DbBatchInput<T>,
    batch: &mut Vec<T>,
    limit: usize,
    delay: Duration,
) -> usize {
    collect_db_batch_until(rx, batch, limit, delay, |_| false).await
}

/// A snapshot is already a complete unit of work. Keep the FIFO order of
/// everything received with it, but don't wait for more live messages.
pub(super) async fn collect_db_batch_until<T>(
    rx: &mut impl DbBatchInput<T>,
    batch: &mut Vec<T>,
    limit: usize,
    delay: Duration,
    is_barrier: impl Fn(&T) -> bool,
) -> usize {
    debug_assert!(batch.is_empty());
    let count = rx.collect_ready(batch, limit).await;
    if count == 0 || count == limit || delay.is_zero() {
        return count;
    }
    let deadline = Instant::now() + delay;
    let timeout = sleep_until(deadline);
    tokio::pin!(timeout);
    let mut checked = 0;
    while batch.len() < limit {
        if batch[checked..].iter().any(&is_barrier) {
            break;
        }
        checked = batch.len();
        if batch.len() >= BURST_ROWS {
            timeout
                .as_mut()
                .reset(deadline.min(Instant::now() + BURST_IDLE));
        }
        let remaining = limit - batch.len();
        tokio::select! {
            biased;
            _ = &mut timeout => break,
            n = rx.collect_ready(batch, remaining) => if n == 0 { break },
        }
    }
    batch.len()
}

/// An idle batch has no timer. The first message starts one fixed window;
/// subsequent messages do not extend it and starve the flush.
pub(crate) struct BatchTimer {
    delay: Duration,
    deadline: Option<Instant>,
    idle: Option<Instant>,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl BatchTimer {
    pub(crate) fn new(delay: Duration) -> Self {
        Self {
            delay,
            deadline: None,
            idle: None,
            sleep: None,
        }
    }

    pub(crate) fn start(&mut self) {
        let now = Instant::now();
        self.idle = Some(now + BURST_IDLE);
        if self.deadline.is_none() {
            let deadline = now + self.delay;
            self.deadline = Some(deadline);
            self.sleep = Some(Box::pin(sleep_until(deadline.min(now + BURST_IDLE))));
        }
    }

    pub(crate) fn is_due(&self) -> bool {
        self.deadline.is_some_and(|end| Instant::now() >= end)
    }

    // At the tail of a burst, don't park ready writes for a whole window.
    // More input may extend the idle interval, never the first-row deadline.
    pub(crate) async fn elapsed(&mut self) {
        // Recheck the latest idle deadline only when the sleep wakes, avoiding
        // timer-wheel updates for each message in a continuously active batch.
        let (Some(sleep), Some(limit), Some(idle)) = (&mut self.sleep, self.deadline, self.idle)
        else {
            return std::future::pending().await;
        };
        sleep.as_mut().await;
        let end = limit.min(idle);
        if Instant::now() < end {
            sleep.as_mut().reset(end);
            sleep.as_mut().await;
        }
    }
}

pub(crate) trait BatchedWorker {
    type Message: Send + 'static;

    fn rx(&mut self) -> &mut UnboundedReceiver<Self::Message>;

    fn tx(&self) -> UnboundedSender<Self::Message>;

    fn start(self, shutdown: &crate::shutdown::Shutdown)
    where
        Self: Sized + Send + 'static,
    {
        shutdown.spawn_worker(async move {
            let mut worker = self;
            run_batched_worker(&mut worker).await;
        });
    }

    fn worker_name(&self) -> &'static str;

    fn batch_delay(&self) -> Duration;

    fn should_flush(&self) -> bool;

    fn is_idle(&self) -> bool;

    fn reset_batch(&mut self);

    fn handle_message(&mut self, msg: Self::Message) -> impl Future<Output = ()> + Send;

    fn flush(&mut self) -> impl Future<Output = ()> + Send;
}

pub(crate) async fn run_batched_worker<W>(worker: &mut W)
where
    W: BatchedWorker + Send,
{
    tracing::info!(worker = worker.worker_name(), "Worker started");
    let receive_metrics = WorkerReceiveMetrics::new(worker.worker_name());
    // Bound the work per cooperative receive. A single receive may span multiple
    // flushes; never let a queue burst move a row across its deadline or barrier.
    const READY_LIMIT: usize = 32;
    let mut ready = Vec::new();
    let mut timer = BatchTimer::new(worker.batch_delay());
    loop {
        let count = tokio::select! {
            biased;
            _ = timer.elapsed() => {
                worker.flush().await;
                worker.reset_batch();
                timer = BatchTimer::new(worker.batch_delay());
                continue;
            }
            count = worker.rx().recv_many(&mut ready, READY_LIMIT) => count,
        };
        if count == 0 {
            if !worker.is_idle() {
                worker.flush().await;
                worker.reset_batch();
            }
            tracing::warn!(
                worker = worker.worker_name(),
                "Worker is idle and worker closed, exiting"
            );
            break;
        }
        receive_metrics.record(count);
        for msg in ready.drain(..) {
            timer.start();
            worker.handle_message(msg).await;
            if worker.should_flush() || timer.is_due() {
                worker.flush().await;
                worker.reset_batch();
                timer = BatchTimer::new(worker.batch_delay());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::SpacetimeUpdateMessages;
    use super::super::worker_channel::{UnboundedReceiver, UnboundedSender, unbounded_channel};
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn event_batch_deadline_starts_at_first_row_and_does_not_slide() {
        let (tx, mut rx) = unbounded_channel();
        let mut batch = Vec::new();
        let delay = Duration::from_secs(2);
        {
            let receive = collect_db_batch(&mut rx, &mut batch, 10, delay);
            tokio::pin!(receive);
            assert!(futures::poll!(&mut receive).is_pending());
            tokio::time::advance(delay * 3).await;
            tx.send(1).unwrap();
            assert!(futures::poll!(&mut receive).is_pending());
            tokio::time::advance(delay / 2).await;
            tx.send(2).unwrap();
            assert!(futures::poll!(&mut receive).is_pending());
            tokio::time::advance(delay / 2).await;
            assert_eq!(futures::poll!(&mut receive), std::task::Poll::Ready(2));
        }
        assert_eq!(batch, [1, 2]);
    }

    #[tokio::test]
    async fn snapshot_ends_a_pending_live_batch_without_reordering_it() {
        let (tx, mut rx) = unbounded_channel();
        let mut batch = Vec::new();
        tx.send("live").unwrap();
        {
            let receive =
                collect_db_batch_until(&mut rx, &mut batch, 10, Duration::from_secs(60), |msg| {
                    *msg == "snapshot"
                });
            tokio::pin!(receive);
            assert!(futures::poll!(&mut receive).is_pending());
            tx.send("snapshot").unwrap();
            tx.send("newer").unwrap();
            assert_eq!(futures::poll!(&mut receive), std::task::Poll::Ready(3));
        }
        assert_eq!(batch, ["live", "snapshot", "newer"]);
    }

    #[tokio::test]
    async fn full_event_batch_returns_with_sender_still_alive() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        for row in 1..=3 {
            tx.send(row).await.unwrap();
        }
        let mut batch = Vec::new();
        assert_eq!(
            futures::poll!(Box::pin(collect_db_batch(
                &mut rx,
                &mut batch,
                2,
                Duration::from_secs(60)
            ))),
            std::task::Poll::Ready(2)
        );
        assert_eq!(batch, [1, 2]);
        assert_eq!(rx.try_recv().unwrap(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn burst_tail_flushes_early_without_sliding_past_the_original_deadline() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        for i in 0..BURST_ROWS {
            tx.try_send(i).unwrap();
        }
        let mut batch = Vec::new();
        let start = Instant::now();
        assert_eq!(
            collect_db_batch(&mut rx, &mut batch, 64, Duration::from_secs(2)).await,
            BURST_ROWS
        );
        assert_eq!(start.elapsed(), BURST_IDLE);
        let mut timer = BatchTimer::new(Duration::from_millis(100));
        timer.start();
        tokio::time::advance(Duration::from_millis(50)).await;
        timer.start();
        timer.elapsed().await;
        assert_eq!(start.elapsed(), BURST_IDLE + Duration::from_millis(100));
    }

    struct TestWorker {
        rx: UnboundedReceiver<SpacetimeUpdateMessages<u8>>,
        flushed: UnboundedSender<Vec<u8>>,
        messages: Vec<u8>,
        delay: Duration,
        limit: usize,
    }

    impl BatchedWorker for TestWorker {
        type Message = SpacetimeUpdateMessages<u8>;
        fn rx(&mut self) -> &mut UnboundedReceiver<SpacetimeUpdateMessages<u8>> {
            &mut self.rx
        }
        fn tx(&self) -> UnboundedSender<SpacetimeUpdateMessages<u8>> {
            panic!("not needed by runner")
        }
        fn worker_name(&self) -> &'static str {
            "test_worker"
        }
        fn batch_delay(&self) -> Duration {
            self.delay
        }
        fn should_flush(&self) -> bool {
            self.messages.len() >= self.limit
        }
        fn is_idle(&self) -> bool {
            self.messages.is_empty()
        }
        fn reset_batch(&mut self) {}
        async fn handle_message(&mut self, msg: SpacetimeUpdateMessages<u8>) {
            let SpacetimeUpdateMessages::Insert { new, .. } = msg else {
                panic!("unexpected message")
            };
            self.messages.push(new);
        }
        async fn flush(&mut self) {
            // Keep the worker's reusable allocation across batch flushes.
            self.flushed.send(self.messages.split_off(0)).unwrap();
        }
    }

    fn message(new: u8) -> SpacetimeUpdateMessages<u8> {
        SpacetimeUpdateMessages::Insert {
            event: None,
            new,
            database_name: 1,
        }
    }

    #[tokio::test]
    async fn batch_timer_is_unarmed_until_first_message_and_does_not_extend() {
        let mut timer = BatchTimer::new(Duration::from_secs(60));
        assert!(timer.deadline.is_none());
        assert!(timer.sleep.is_none());
        assert!(futures::poll!(Box::pin(timer.elapsed())).is_pending());
        assert!(
            timer.sleep.is_none(),
            "idle batches do not allocate a Sleep"
        );
        timer.start();
        let deadline = timer.deadline;
        timer.start();
        assert_eq!(timer.deadline, deadline);
    }

    #[tokio::test]
    async fn cancelling_elapsed_reuses_one_pinned_sleep_and_fixed_deadline() {
        let mut timer = BatchTimer::new(Duration::from_secs(60));
        timer.start();
        let deadline = timer.deadline;
        let allocation = timer.sleep.as_ref().unwrap().as_ref().get_ref() as *const Sleep;
        for _ in 0..128 {
            // Each poll drops a pending elapsed future, like a select whose
            // receive branch won. The underlying timer must survive unchanged.
            assert!(futures::poll!(Box::pin(timer.elapsed())).is_pending());
            timer.start();
            assert_eq!(timer.deadline, deadline);
            assert_eq!(
                timer.sleep.as_ref().unwrap().as_ref().get_ref() as *const Sleep,
                allocation
            );
        }
    }

    #[tokio::test]
    async fn messages_after_deadline_do_not_rearm_the_timer() {
        let mut timer = BatchTimer::new(Duration::from_millis(5));
        timer.start();
        let deadline = timer.deadline.unwrap();
        tokio::time::sleep_until(deadline).await;
        timer.start();
        assert_eq!(timer.deadline, Some(deadline));
        tokio::time::timeout(Duration::from_secs(1), timer.elapsed())
            .await
            .unwrap();
        assert!(timer.sleep.as_ref().unwrap().is_elapsed());
    }

    #[tokio::test]
    async fn idle_workers_do_not_flush_before_first_message_or_between_batches() {
        let (tx, rx) = unbounded_channel();
        let (flushed, mut batches) = unbounded_channel();
        let mut worker = TestWorker {
            rx,
            flushed,
            messages: Vec::new(),
            delay: Duration::from_millis(5),
            limit: 10,
        };
        assert_eq!(worker.messages.capacity(), 0);
        let task = tokio::spawn(async move {
            run_batched_worker(&mut worker).await;
            worker
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(25), batches.recv())
                .await
                .is_err()
        );
        tx.send(message(1)).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), batches.recv())
                .await
                .unwrap(),
            Some(vec![1])
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(25), batches.recv())
                .await
                .is_err()
        );
        tx.send(message(2)).unwrap();
        drop(tx);
        let worker = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batches.recv().await, Some(vec![2]));
        assert!(worker.messages.is_empty());
        assert!(worker.messages.capacity() > 0); // flush preserved the allocation
    }

    #[tokio::test]
    async fn closed_channel_drains_all_batches_and_flushes_partial_batch_without_waiting() {
        let (tx, rx) = unbounded_channel();
        let (flushed, mut batches) = unbounded_channel();
        for value in 0..5 {
            tx.send(message(value)).unwrap();
        }
        drop(tx);
        let mut worker = TestWorker {
            rx,
            flushed,
            messages: Vec::new(),
            delay: Duration::from_secs(60),
            limit: 2,
        };
        tokio::time::timeout(Duration::from_secs(1), run_batched_worker(&mut worker))
            .await
            .unwrap();
        assert_eq!(batches.try_recv().unwrap(), vec![0, 1]);
        assert_eq!(batches.try_recv().unwrap(), vec![2, 3]);
        assert_eq!(batches.try_recv().unwrap(), vec![4]);
        assert!(batches.try_recv().is_err());
    }

    #[tokio::test]
    async fn expired_window_splits_a_ready_burst_across_receives() {
        let (tx, rx) = unbounded_channel();
        let (flushed, mut batches) = unbounded_channel();
        let mut worker = TestWorker {
            rx,
            flushed,
            messages: Vec::new(),
            delay: Duration::ZERO,
            limit: 100,
        };
        for id in 0..70 {
            tx.send(message(id)).unwrap();
        }
        drop(tx);
        run_batched_worker(&mut worker).await;
        for id in 0..70 {
            assert_eq!(batches.try_recv().unwrap(), vec![id]);
        }
        assert!(batches.try_recv().is_err());
    }

    #[tokio::test]
    async fn size_threshold_flushes_without_waiting_for_deadline() {
        let (tx, rx) = unbounded_channel();
        let (flushed, mut batches) = unbounded_channel();
        let mut worker = TestWorker {
            rx,
            flushed,
            messages: Vec::new(),
            delay: Duration::from_secs(60),
            limit: 2,
        };
        let task = tokio::spawn(async move {
            run_batched_worker(&mut worker).await;
        });
        tx.send(message(1)).unwrap();
        tx.send(message(2)).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), batches.recv())
                .await
                .unwrap(),
            Some(vec![1, 2])
        );
        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }
}
