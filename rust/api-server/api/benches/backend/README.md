# Mixed regional update replay

For process startup, snapshots, HTTP, WebSockets and background writes in
the running server, see the [full server replay](service.md).

The [12 paired passes](grouped-writes.csv) with binary COPY, grouped commits
and statement-level XP history triggers measured **1,834 → 407 ms** median
elapsed time (4.51×); each pair exceeded 4×. API process CPU fell from
271.01 to 258.90 ms (4.5%). The elapsed-time result depends on the sync
latency of the test disk and on a sustained backlog.

The [confirmation series](grouped-writes-confirm.csv) measured **1,831 →
413 ms** (4.44×). Across both series, the medians were **1,834 → 411 ms**
(4.46×), and 23 of 24 individual pairs exceeded 4×. The median of the
individual speedups was 4.42×. Combined process CPU medians were 270.92
and 258.50 ms. This measures a database-bound burst on one host.

From `rust/api-server`, set `XP_WIRE` to the private region-14 wire capture
and `XP_WRITE_TEST_URL` to a **disposable** TimescaleDB database named
`xp_replay_scratch`. The test creates a random schema and drops it on success.
Use the server binary's feature selection:

```sh
cargo test --locked --offline -p api --lib \
  --features tokio-worker-queues,spacetimedb-tokio-websockets-rustls \
  replay_backend -- --ignored --nocapture
```

The timer includes transaction decode, pairing, XP, inventory and mobile
worker delivery, player action and stamina cache updates, background ranking,
database writes and shutdown drain. Fixture loading, reference construction,
schema setup, final queries and cleanup are outside the timer. Process CPU
includes the ranking thread and excludes the database server. Wall time
includes the wait for PostgreSQL.

The capture (SHA-256 `c5c7878915085400621d32396d72a8d93c37ca80e6e2fc13859a3613a3bb3997`)
has 124,637 transactions. The replay handles matched old/new pairs only:
37,649 XP, 7,723 inventory, 42,290 mobile, 148,738 action and 46,885 stamina.
It checks the observed and trigger-generated XP scores as multisets, verifies
final player/skill scores against a separate pass and checks that inventory
persisted. Use `replay_xp_parity` for subscribed delivery and
`batch_trigger_and_grouped_writes_preserve_history` for rollback, all eight
history fields, key changes and migration reversal. `XP_LEGACY_TRIGGER=1` retains
the old row trigger for comparison.

This is a burst test with one database connection, 60-second flush windows,
size thresholds of 1,300 XP and 250 inventory rows and a yield every 32
transactions. It uses the SDK streaming decoder instead of the socket's
native small-gzip fast path. It omits network I/O, SDK callback dispatch,
other tables, snapshots, clients and HTTP traffic. See the [full server
replay](service.md) for measurements including those paths.

## Grouping durable writes

The original API made 29 separate XP commits and three inventory writes.
`pg_stat_io` showed about 38 ms per WAL sync on the test host. The writers
now commit consecutive upserts together, retaining individual state statements
and trigger events. Groups starting with at least 256 XP events use binary
COPY, allowing up to 6 ms for the next flush within a 400 ms grouping window.
Smaller first batches use the array writer. The XP writer checks limits
between flushes (32 flushes, 48,000 combined rows or 400 ms). The mixed
replay measured groups stopping at deletes. The later full-server build
also groups XP deletes of up to 100 keys, stopping at snapshot barriers.
Inventory groups up to five ready operations, checks a 100 ms limit between
them and stops before changelog entries or deletes over 1,000 keys.
Savepoints isolate subsequent statement errors. Earlier writes in a group
become visible together at commit; under backlog this can delay the first
notification. A database outage during commit can affect the entire group.

The `m20261218_000001_batch_experience_history` migration records state
history from PostgreSQL transition tables, with a row-trigger fallback for
updates targeting the primary key. Both `fsync` and `synchronous_commit`
were on. The API was pinned to CPU 5 and PostgreSQL 18.7 / TimescaleDB 2.32.1
to CPUs 12–15. The same saved baseline executable was used throughout. Run the
test binaries directly with `taskset -c 5`, alternating baseline-first and
candidate-first, with an isolated server and a checkpoint before each
series to make existing WAL segments available for reuse. The unchanged
baseline uses the original row trigger. Both runs keep the same tables,
indexes, continuous aggregates, fixture, batch sizes and queue backend.

Before switching to COPY, eight alternating pairs after a database checkpoint (existing WAL segments
available for reuse) measured **1,802 → 425 ms** median elapsed time, **4.24×**
on this burst. API CPU was **270.32 → 258.73 ms**. Raw elapsed times in ms:

| Pair | Baseline | Grouped |
|---|---:|---:|
| 1 | 1553 | 401 |
| 2 | 1286 | 410 |
| 3 | 1847 | 416 |
| 4 | 1731 | 464 |
| 5 | 2148 | 403 |
| 6 | 1846 | 433 |
| 7 | 1820 | 491 |
| 8 | 1783 | 488 |

A second eight-pair comparison measured 1,793 → 502 ms (3.57×).
`pg_stat_statements` showed 10.9 MB of WAL for the history array inserts
versus 9.2 MB for binary COPY on the same captured rows. Both indexes remain
in place: replacing the time B-tree with BRIN reduced WAL on a synthetic
400,000-row insert but regressed a two-second tail query before ANALYZE
from 0.86 to 14.89 ms.

These are ratios of medians. Disk latency, WAL segment allocation and queue
depth affect the result. The normal server defaults to 3,000-row thresholds,
2-second windows and up to 50 database connections. Sparse traffic with one
ready flush cannot benefit from sharing commits.

## Comparisons

The server-feature queue benchmark (`bench_worker_queue_hot_paths`, seven
alternating pairs on CPU 5) measured 45.45 → 40.06 ns/message for bursts of
32 and 57.24 → 55.70 ns/message for single-row batches. Handoff measured
575.76 → 584.45 ns/message. These timings include the producer and consumer.

An intermediate version combined XP upserts and history insertion in a
data-modifying CTE. With the API on CPU 5 and TimescaleDB 2.32.1 / PG18 on
CPUs 12–15, median API CPU fell from 270.79 to 263.73 ms, but elapsed time
increased in all six pairs (medians 1.935 → 2.008 s). The final version
keeps the existing two statements in an explicit transaction.

Before grouping database commits, eight alternating pairs measured
**271.55 → 262.39 ms API CPU** (3.4% less, 8/8 pairs lower). Median elapsed
time **increased from 1.912 to 1.963 s** (5/8 pairs faster). A preceding
six-pair run overlapping build activity also showed lower CPU and higher
median elapsed time (275.24 → 265.04 ms and 1.949 → 2.038 s). All runs produced 37,649 observed history
events, 274 XP state rows and 408 inventory rows. The separate subscribed
replay matched the baseline's 113,012 notifications, payload digest
`6d5c24a6925b78e7` and score digest `947a974b0863ea79`.
