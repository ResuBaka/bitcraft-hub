# Full server replay

`service.py` runs an actual `bitcraft-hub-api` executable twice on Linux:
first after migrations on an empty database, then after a graceful restart
with the first pass's data. It starts an isolated TimescaleDB container,
binds both WebSockets and HTTP on loopback, and stops the container on exit.
No application database, upstream token or external game connection is needed.

From `rust/api-server`:

```sh
cargo build --locked --offline -p bitcraft-hub-api
python api/benches/backend/service.py target/debug/bitcraft-hub-api
```

Set `XP_WIRE` to the same private capture as the [mixed replay](README.md).
Set `XP_SUBSCRIBER` to a player ID with an XP update in that capture. Keep
both settings identical between binaries. The harness verifies the capture
SHA-256, skips its authentication frame, and uses a synthetic identity.
Default CPU affinity is `API_CPUS=2-9` and `DB_CPUS=12-15`; adjust both to
fit the host. Docker needs the `timescale/timescaledb:2.32.1-pg18` image.
The benchmark runs the executable with a temporary working directory,
configuration and home directory. Use a trusted local binary.

## Online comparisons

```sh
ONLINE=1 python api/benches/backend/service.py --series "$OLD" "$NEW" "$NEW" "$OLD"
ONLINE=1 LIVE_PASSES=5 FRONTEND=1 python api/benches/backend/service.py --series "$OLD" "$NEW" "$NEW" "$OLD"
ONLINE=1 LIVE_PASSES=5 FRONTEND=1 python api/benches/backend/service.py --series "$NEW" "$OLD" "$OLD" "$NEW"
```

Each series shares one disposable cluster, creating separate databases for
each binary run. `ONLINE=1` keeps the server and sockets open until the
database is quiet and counts match. `LIVE_PASSES=5` repeats the same 124,637
transactions five times after one set of snapshots per phase. It also
multiplies HTTP request counts by five. `FRONTEND=1` adds two concurrent
clients rotating through items and cargo, recipes, and market descriptions
using MessagePack and browser compression offers.

`REPLAY_PROFILE=throughput` is an optional, separate experiment. It pins the
API to CPUs 0–7 and PostgreSQL to 8–15, creates the disposable cluster with
128 MB WAL segments, and sets `wal_buffers=64MB`, `shared_buffers=512MB`,
`wal_init_zero=off` and `wal_writer_delay=40ms`. Both binaries in a series
use the same settings. `fsync` and `synchronous_commit` remain on. Changing
WAL segment size requires a new cluster or offline administration. These
settings do not change the application's database. Compare results within
each profile; the default profile still uses four database CPUs.

[Per-phase results](service.csv), Linux development builds, December 15
baseline (`dec15`) and December 18 candidate (`b16`). Times in seconds are
medians across runs of each binary. Compute the total within each run
before taking its median.

| Online workload | Pairs | Old cold | New cold | Old warm | New warm | Old total | New total | Speedup |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| One pass, 60 HTTP requests per phase | 2 | 12.332 | 2.664 | 4.096 | 0.897 | 16.427 | 3.561 | 4.61× |
| Five passes, 600 HTTP requests per phase | 4 | 18.952 | 4.137 | 16.921 | 2.379 | 35.865 | 6.584 | 5.45× |

Adjacent pairs ranged from 4.10× to 5.77×. WAL sync latency varied
substantially; these are local measurements on durable storage. The
five-pass warm catalog median fell from 10.53 to 0.65 ms. Warm smaller
HTTP request p95 rose from 7.63 to 9.95 ms and cold p99 from 16.84 to
84.61 ms. Time from launch until both sockets received an XP notification
fell from 2.17 to 2.01 s cold and rose from 0.58 to 0.92 s warm. These
are medians of per-run statistics. Cold HTTP payload sizes vary with
catalog readiness. All processes exited successfully around 30–32 s
from launch, including the player-transfer grace period.

Within each workload and phase the four state checksums and two event
checksums matched across all runs. XP history compares player, skill,
previous and new XP, and region. Location attribution depends on the
relative progress of independent mobile and XP workers and varied even
between baseline runs. The CSV includes cumulative attribution counts;
the comparison does not establish per-event location parity.

Executable SHA-256:

* `dec15`: `872ffc83e720a293611825359e1f061f29b110346bbb46b4370af4e89417eaeb`
* `b16`: `e900c4ec7c239d997979270294face36dfacb4c8796c23dfb88d4970b4184b18`

## What is timed

* The clock starts at process launch. Schema creation and capture preparation
  run before the clock. The API still checks migrations and loads its state.
* The loopback server adapts six older snapshots to the current subscription
  layout. It appends default values for newer description fields, merges
  food and buff descriptions into the main subscription, and returns an
  empty snapshot for presets. Transactions follow the snapshots in capture
  order, at maximum speed, with original compression. This changes their
  timing relative to the original live feed.
* After the region leaves `syncing`, two clients subscribe to region status
  and a player's XP history. Two concurrent HTTP callers make 60 requests in
  total, rotating through items, building descriptions and region status.
  The region can become ready before database workers have saved the catalog.
  The HTTP byte totals make that difference visible. Report cold and warm
  latency percentiles separately.
* The harness waits for all 37,649 XP update callbacks, the HTTP responses
  per pass and a post-commit notification at **each** socket per phase.
  Without `ONLINE=1`, it requests graceful shutdown to flush partial
  batches before measuring database inactivity. `pg_stat_activity` measures the last
   client-backend state change before 350 ms of inactivity. New online runs
   require 2.3 s of inactivity to catch late two-second timers. Neither
   idle interval is included in elapsed time. The harness
  checks six database counts at that point, then waits for a successful
  process exit and reports whole-table checksums for location, vault, XP
  and inventory. Two additional checksums cover craft and XP events without
  their generated IDs or timestamps. The activity timestamp estimates completion of the burst;
  it does not include subsequent player-transfer grace timers. Process exit
  time is reported separately. API CPU is sampled from `/proc`, excluding
  PostgreSQL and the load generator. WAL sync counts and mean durations
  come from the disposable cluster's `pg_stat_io` counters through exit.

Use the sum of cold and warm elapsed times for one complete workload, and
also inspect the two phases individually. Compare alternating runs on the
same host with identical build profiles and durable database settings.
This tests one region and a finite burst. It does not cover the separate
global database, map resource synchronization, real Internet latency,
steady-state capacity across all regions, or every HTTP route.

## Changes exercised by b16

* The location worker expands at most 96,000 rows per snapshot batch and
  queues at most two batches behind the writer. This trades more bounded
  buffer space for fewer commits. Live thresholds stay at 3,000. Snapshot
  keys are unique within each batch; later batches can replace them.
  A sample of keys chooses between binary COPY and the indexed comparison.
  PostgreSQL still enforces uniqueness across every row. If COPY hits a
  conflicting key, the worker retries the statement as an upsert.
* New vaults use the same COPY path, bounded by the existing 32,768-row
  comparison window. Moved keys fall back to upsert. Live vault changes
  coalesce by entity and collectible, with deletes scoped to a region.
* Staged regional snapshots can use the target primary key directly when
  the target is empty. A savepoint protects the stage on a uniqueness
  conflict. Inventory write statements retain their byte cap and commit
  together within each snapshot comparison.
* Shared batch timers can flush burst tails after 75 ms of inactivity
  once 32 rows have arrived, capped by the original first-row deadline.
  Craft events still trigger a write at 500 rows.
  A backlogged worker can now include up to 16,000 ready events in a single
  attempt. Data and constraint errors split a rejected burst back into
  500-row batches. For outages and timeouts the existing retry policy
  applies to the whole burst, so more events can be affected after all
  retries. `craft_activity_dropped_total` records the affected count.
* The duplicate-index migration checks the PostgreSQL catalog for a valid
  matching index before dropping a redundant one. Index DDL takes table
  locks; account for this when scheduling production migrations. Reversal
  rebuilds the five original indexes.
* A separate migration replaces the full location dimension index with
  a partial interior index and drops two vault indexes. The service uses
  the composite primary key for entity lookups. External queries filtering
  only by collectible ID may need a separate index. Reversal restores
   all three original definitions.

## December 19 follow-up

[b31 results](service-b31.csv) and [b32 results](service-b32.csv) use
the longer online quiet check. Only `standard31A` uses the original
four-core database profile. All other series here use `throughput`.
The denominator and numerator are medians of cold + warm totals within
each binary. The last column also shows the range across adjacent pairs.

| Build | Profile | Passes | Pairs | Dec 15 (s) | Candidate (s) | Speedup | Paired range |
|---|---|---:|---:|---:|---:|---:|---:|
| b31 | default | 1 | 1 | 16.285 | 3.586 | 4.54× | 4.54× |
| b31 | throughput | 1 | 2 | 12.889 | 1.735 | 7.43× | 7.22–7.65× |
| b31 | throughput | 5 | 2 | 24.150 | 3.211 | 7.52× | 4.64–10.15× |
| b32 | throughput | 1 | 4 | 11.929 | 1.813 | 6.58× | 5.72–9.75× |
| b32 | throughput | 5 | 2 | 32.820 | 3.026 | 10.85× | 10.78–10.93× |

Only the sustained b32 series exceeded 10× in both pairs. In the short
b32 series the baseline varied from 10.899 to 18.068 s as WAL sync
latency varied, while b32 ranged from 1.710 to 1.906 s. All six state
and event checksums matched by phase and workload, with the XP attribution
limitation described above. These results belong to the named builds;
later inventory comparison experiments are excluded.

* `b31`: `8850ef9bf429b8f1782a265d3821fe413cbcf88757165cc9df3d72287ea95513`
* `b32`: `df94a5909f758537656a67cf251e3604f4a98cfc514c60a4e71e37d511be2450`

## After restart: b35 against archived timings

The original executable was lost when the host restarted. The comparison
below uses the December 15 medians in [service.csv](service.csv) and new
[per-phase b35 results](service-b35.csv). It measures the combined effect of
the application and database configuration. There is no fresh pair against
December 15, and no measurement of that binary with `throughput-smt`.

| Online workload | Archived total | b35 median | b35 range | Historical ratio | Runs ≥10× |
|---|---:|---:|---:|---:|---:|
| One pass | 16.427 s | 1.638 s | 1.496–1.757 s | 10.03× | 4/8 |
| Five passes | 35.8645 s | 3.173 s | 2.951–3.362 s | 11.30× | 5/5 |

These are medians of **cold + warm per run**. Use all `buf35b` and
`buf35short` runs for one pass, and all `buf35long` runs for five passes.
The short median clears the threshold by only 4.7 ms. The two short series
individually had medians of 1.505 and 1.695 s. Storage sync latency varies;
the result does not establish a reliable 10× minimum.

`throughput-smt` uses eight physical database cores with both hardware
threads on this host (`8-15,24-31`), compared with four database CPUs in
the archived measurements. The API uses `0-7`. It sets 256 MB WAL segments,
192 MB WAL buffers, 512 MB shared buffers, `wal_writer_delay=40ms`,
`wal_init_zero=off` and `wal_sync_method=fdatasync`. Both `fsync` and
`synchronous_commit` were on. This is a disposable benchmark cluster only.
Check CPU topology before reproducing on another host. From `rust/api-server`
with `XP_WIRE` and `XP_SUBSCRIBER` set:

```sh
export ONLINE=1 REPLAY_PROFILE=throughput-smt
api=target/debug/bitcraft-hub-api
python api/benches/backend/service.py --series "$api" "$api" "$api"
python api/benches/backend/service.py --series "$api" "$api" "$api" "$api" "$api"
LIVE_PASSES=5 FRONTEND=1 python api/benches/backend/service.py --series "$api" "$api" "$api" "$api" "$api"
```

For comparison, b35 took 2.369 s in one short run on the original
four-CPU database profile (`standard35`, 6.93× against the archived median).
On `throughput`, its short median was 1.7525 s (`short35`, `repeat35`) and
the sustained median was 3.1035 s (`restart35`, `sustained35`). Against the
December 15 `throughput` medians from the b32 series these are 6.81× and
10.57×. These profiles include different settings and should not be pooled.

The profiler cache retained b16 with its original SHA-256. All six state
and event checksums matched b16 in each phase of each workload. The
`smtControl` and `smtControlLong` b16 runs took 4.622 s and 4.535 s
respectively. Two sockets received post-commit XP history notifications
in every phase. The subscriber was selected again from the same wire capture
after restart, so its identity may differ from the original subscriber.
XP location attribution remains timing-dependent. In the five-pass runs
the warm catalog median was 0.582 ms, small HTTP p95 was 5.148 ms and both
sockets received their first notification by a median of 0.434 s. The
30–31 s graceful shutdown remains outside the burst measurement.

b35 SHA-256: `e5f105b4e02f6100a4b593e746bd1fa81586a750f4e6b824bdc7db2baec2e155`.

### Changes since b16

* The SDK decodes short frames already available on a native socket in up
  to eight batches of 192 frames, delivering them in arrival order. Capture
  and debug logging retain serial decoding. This optimization now lives in
  the SDK fork under `parallel-frame-decoding`.
* Snapshot limits rise to 150,000 location rows (up to three concurrent
  writes), 81,920 vault collectibles and 12,000 inventories. Sparse
  vault repairs can share a write across comparison batches. These limits
  increase peak memory; the inventory statement byte limit still applies.
  b32 also reads the item and recipe catalogs on separate startup tasks
  and divides large new vault batches into two concurrent writes.
  b35 streams up to four inventory comparison queries concurrently, waiting
  for all of them to succeed before writing a batch or queuing stale deletes.
* State workers flush after 75 ms of inactivity even for small batches,
  retaining the configured maximum delay. Sparse traffic can generate
  more commits. Event writers retain the 32-row idle threshold.
* Large craft writes use binary COPY. XP observations from consecutive
  operations share one COPY after ordered state updates in the same
  transaction. Notifications follow commit.
* Migration 000004 replaces the descending XP time index with an ascending
  B-tree. Recent-first queries can scan backwards. Migration 000005 drops
  building and project indexes on craft events. The API reads by claim;
  external queries filtering by building or project may slow down. Allow
  for index build space and table locks during deployment or rollback.
