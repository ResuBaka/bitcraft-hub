# Live craft event INSERT replay

The live [writer](../../src/crafting/events/insert.rs) now binds nullable SQLx
arrays directly. One statement covers all normal batch sizes, including timer
tails. Explicit IDs and omitted columns still take the ORM path. The current
[replay](replay.rs) compares it with `insert_many(...).exec_without_returning(...)`
and checks every stored row and generated ID. The 30-second timeout, three
attempts, 5-second backoffs and dropped-row counter apply to both paths.

On a region-12 replay (19,228 events, 86 flushes of 31–500 rows, ten alternating
pairs on a local tmpfs PostgreSQL 18 instance), median client CPU per pass was
22.54 → 6.83 ms and median flush p95 was 4.19 → 3.07 ms. Variable-size VALUES
also retained separate SQL and parameter metadata in the pool for each shape.
The measurements below are historical and use a different writer and database.

## Earlier SeaQuery experiment

The fixed-shape [UNNEST candidate](candidate.rs)
used 61.5–64.1% less client CPU in two runs (lower in all 20 paired blocks),
but its p95 acknowledgment improved in only **9/20 pairs**. The confirmation
run's median p95 was **1.83 ms worse**. At the observed rate the CPU saving
is about 63 ms per 120 s, or 0.05% of one core; it did not justify a possible
tail-latency regression here.

| Median per pass (97 flushes) | Initial: ORM → UNNEST | Pairs lower | Confirmation: ORM → UNNEST | Pairs lower |
|---|---:|---:|---:|---:|
| Client CPU | 101.35 → 39.02 ms | 10/10 | 99.12 → 35.56 ms | 10/10 |
| Total write wall time | 1,723.94 → 1,621.32 ms | 7/10 | 1,676.36 → 1,635.51 ms | 7/10 |
| Flush p50 | 16.23 → 15.59 ms | 10/10 | 16.20 → 15.32 ms | 9/10 |
| Flush p95 | 24.47 → 22.11 ms | 7/10 | 22.07 → 23.90 ms | 2/10 |

The median **paired** p95 delta was −2.33 ms initially and +1.40 ms on
confirmation. [Initial samples](matched.samples) and
[confirmation samples](confirmation.samples) include client CPU and every
acknowledgment. This is not a measurement of deployed API CPU or p95.

## Input

On 2026-11-23 the nine-region API recorded 48,309 craft events in 97 flushes
in its matched 120-second metrics window. The timer/cap produced **96 × 500
and 1 × 309**, mean 498.03. These are real rows in their original batches;
no sampling, filling, sorting by timestamp, or coalescing.

[`capture.py`](capture.py) reads a bounded reverse primary-key scan in one
read-only snapshot of the single append-only writer. `xmin` identifies each
committed INSERT transaction; increasing generated `id` reconstructs queue
order. The script requires an older transaction beyond the 97 used, contiguous
transaction groups, and (for a historical end ID) a successor in a different
transaction. The fixture ends at ID 137625248, chosen by the last transaction
whose event times ended before the metrics window closed. Event time is not
commit time; the independently observed row and flush totals match. IDs
137576940–137625248 span event times 17:08:58.759607–17:10:58.766383 UTC.
Fixture SHA-256: `a94e372dc7fb5681b494f52d97ff7e2cd02fdf3d2fc9bcf1127e191240ab94ed`.
Raw game payloads are kept locally.

All 48,309 events are hits (874 crits); each of `building_entity_id`,
`claim_entity_id`, `recipe_id`, `craft_count`, `progress`, and `is_crit` has
**zero NULLs**. Completion and missing-context behavior is tested separately.

## Measurement and equivalence

The earlier replay started with identical `Vec<ActiveModel>` batches.
Timing includes statement construction/binding, pool acquisition, transfer,
indexes, and durable acknowledgment. Baseline was the previous
`Entity::insert_many(batch.clone()).exec(&db)` including `RETURNING id`.
The candidate issues one autocommit INSERT without returning unused IDs.
It binds eleven typed column arrays plus a six-bit NULL mask (the SeaQuery
PostgreSQL binder requires dense primitive arrays), and orders the input
by `WITH ORDINALITY` before assigning sequence defaults. Both paths use
SeaORM's connection and query metrics. The candidate falls back to the
original insert below 309 rows, for explicit IDs, or for omitted non-ID
columns. Every captured flush took the fixed path. The worker retained
its 30-second timeout, three attempts, 5-second backoffs, and final
dropped-row counter.

Same-host isolated PG 18.3, logged table with `bigserial` PK and all three
live composite indexes; fsync, full-page writes and synchronous commit on.
One warm loopback connection, single-thread Tokio client pinned to CPU 11
(Ryzen 9 9950X3D), release build. One discarded warm-up per arm, then ten
paired passes per run alternating first writer. CPU is Linux client thread CPU;
p95 is the nearest rank among each pass's 97 flushes. Each pass truncates
and restarts the sequence before timing, then reads back every row in ID
order and compares every column and generated ID against the captured input.
The initial run generated IDs starting at 1 and compared with a correspondingly
rebased expectation. Confirmation set the sequence start to the first original
ID and matched the unmodified source rows exactly, including every ID.
The relatively small empty-start index trees, no competing writers on the
disposable instance, and absence of queue waits limit generalization to live
latency. This measures the complete writer alternatives, not SQL syntax alone.

`craft_activity_insert_edge_cases` compares the full stored ORM/array models
with mixed nullable values, false/zero and integer extremes, identical events,
decreasing timestamps and microsecond precision. It exercises a pool-wait
timeout, a failing 500th row (atomic rejection, normal sequence gaps), retry,
an omitted column with a non-NULL database default, explicit IDs and empty
input. The paused-clock worker test injects three failures, checks the
identical statement and binds on each attempt and both 5-second backoffs,
then checks that the next batch is attempted. A timeout after sending an
append still has the existing ambiguous commit/duplicate risk; these
changes do not make retries idempotent.

## Reproduce

From `rust/api-server`, capture privately from a running writer. Omit the
final ID to capture the most recent 97 complete transactions instead.

```sh
bench=api/benches/craft-activity
umask 077
private=$(mktemp -d)
python3 "$bench/capture.py" SOURCE_CONTAINER SOURCE_DB "$private/events.json" 137625248
export CRAFT_ACTIVITY_FIXTURE="$private/events.json"
```

Start a **new disposable PostgreSQL instance** with database name
`craft_event_replay` (checked before DDL). The replay creates a private
schema on it. Example for loopback Docker:

```sh
docker run -d --rm --name craft-event-bench -p 127.0.0.1::5432 \
  -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=craft_event_replay \
  timescale/timescaledb:latest-pg18
# After startup:
port=$(docker port craft-event-bench 5432/tcp | cut -d: -f2)
export CRAFT_ACTIVITY_TEST_URL="postgres://postgres@127.0.0.1:$port/craft_event_replay"
export CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_DEBUG=0
features=tokio-worker-queues,spacetimedb-tokio-websockets-rustls
cargo test --release --locked -p api --features "$features" --lib \
  craft_activity_insert_edge_cases -- --ignored
taskset -c 11 cargo test --release --locked -p api --features "$features" --lib \
  compare_craft_activity_inserts -- --ignored --nocapture > replay.log
python3 api/benches/live-progressive-writes/summary.py replay.log
docker stop craft-event-bench
```
