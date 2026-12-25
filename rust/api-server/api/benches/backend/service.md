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

## Snapshot-only restarts

```sh
STARTUP_REGIONS=9 RESOURCE_ROWS=300000 REPLAY_PROFILE=throughput \
  python api/benches/backend/service.py --series "$OLD" "$NEW" "$NEW" "$OLD"
```

Set `XP_WIRE` as above. With `STARTUP_REGIONS` (1–9), the default run skips
live traffic and doesn't need `XP_SUBSCRIBER`. Region 14 gets the recorded
snapshots. The recording lacks resource health and the dedicated map feed,
so every region also gets synthetic health and map subscriptions with disjoint IDs
and `RESOURCE_ROWS` nodes per region (default 300,000). Additional regions
only have these resource rows. The cold run populates the mirrors; on the
warm restart one node per region moves and loses one HP. The default
regional slot limits apply. This exercises the real SDK, workers, SQL and
map cluster maintenance with uncompressed snapshot frames on loopback.

Compare **warm** phases for upgrades. `Replay elapsed seconds` runs from
launch to the latest of regional SDK readiness, the health and map commit
logs, and the last observed client database activity. The database check
waits for 2.3 seconds of quiet and excludes the idle interval. Atlas closes
its COPY connection after commit, so `pg_stat_activity` alone can miss
its final write. The schema is already migrated. The server still checks
for migrations and loads its caches. The replay checks each region's
SDK completion and both resource commits, write counts, worker queue
counters and mirror counts before requesting
shutdown. Compare the seven printed checksums by phase across binaries.
For SDK readiness use the last `Regional subscription ready` log time.

To check when users see fresh data, add `ONLINE=1` and set `XP_SUBSCRIBER`.
After sending all regional responses and observing core readiness, the
harness runs the online workload below on region 14 while the independent
map subscriptions and database workers continue. Compare `postcommit WS` for both clients with
`Replay elapsed seconds`, which now includes the live writes. Compare the
three resource checksums and the six online checksums separately by phase.

This estimates completion of a finite input. Production also has global
subscriptions, other regions' non-resource tables, continuous live
updates, WAN transfers and potentially new migrations.

### Resource health backlog

The health listener packs a regional snapshot into one message. One worker
serializes the regional transactions because entity IDs can move between
regions. A live message behind a snapshot waits for its commit. Moving
the receive counter earlier would hide this work; check database completion
as well as the queue. The server executable enables `tokio-worker-queues`.

With the same `XP_WIRE`, run a synthetic health catch-up alongside startup:

```sh
STARTUP_REGIONS=9 RESOURCE_ROWS=300000 REPLAY_HEALTH_UPDATES=65536 \
  REPLAY_HEALTH_RATE=70000 REPLAY_TMPFS=1 REPLAY_DOCKER_ALLOCATOR=1 \
  REPLAY_PROFILE=throughput python api/benches/backend/service.py \
  --series "$OLD" "$NEW" "$NEW" "$OLD"
```

`REPLAY_HEALTH_UPDATES` sets the number of distinct nodes changed **per
region** after regional readiness (default 0, maximum 300,000 and less than
`RESOURCE_ROWS`). The aggregate rate is in updates per second, in groups of
up to 1,024 keys; zero sends them as fast as possible. Each pair of old and
new rows goes through the SDK. With `ONLINE=1` this burst precedes recorded
player traffic. Without `ONLINE`, the harness also samples queue depth about
every 200 ms, reports the highest observed value and waits for receipt.
Peak sampling can miss short spikes. The final database checks cover
region ownership, row count and HP after all writes.

The cold burst changes 589,824 nodes from 100 to 98 HP. The warm snapshot
restores those nodes to 100 and changes one additional node per region,
then a second burst lowers the same 589,824 nodes to 97. This deliberately
stresses both snapshot differences and live writes to existing nodes.
The recording contains no health traffic. Production event mix, ID locality,
snapshot size, disk latency and input rate can all change the result.

On PostgreSQL 18.7, an unpaced baseline run delivered 589,833 health
messages: nine snapshots and 589,824 live updates. At 7.6 seconds on
restart, the last snapshot had just finished and over 580,000 messages
were still waiting. PostgreSQL reported 6.59 seconds executing the live
upserts alone. Most keys already existed. The new statement updates
matching keys first and inserts the remainder, including a conflict
fallback, in one transaction. Live writes use sorted keys and keep the
simple upsert below 128 distinct writes. Batch limits, per-key coalescing,
snapshot ordering, queue accounting and post-commit notifications are
unchanged.

The paced command above used optimized development binaries `3b7dd93bf1eb`
and `8916935a9e46` on loopback. Medians of two observations per cell
(ABBA), with API CPUs 0–7 and DB CPUs 8–15. The last database activity
includes the other workers. RSS is sampled at the database quiet check,
about 2.3 seconds later.

| Measurement | Cold before → after | Warm before → after |
|---|---:|---:|
| Last health snapshot commit (s) | 8.18 → 8.41 | 7.61 → 5.72 |
| Sampled peak queued health messages | 556,804 → 568,472 | 513,796 → 377,604 |
| All health messages received (s) | 14.87 → 12.36 | 14.31 → 9.45 |
| Replay completion (s) | 14.78 → 12.27 | 14.17 → 9.31 |
| Quiet API RSS (MiB) | 112.48 → 115.17 | 100.00 → 102.95 |

All eight processes drained with zero send errors, matching seven table
checksums by phase and the expected health values. The worker receipt
timestamp can lag database completion by one scrape. The cold path still
uses the original snapshot `MERGE`; live traffic can queue behind it.
The speedup is specific to the update-heavy test. This small series
doesn't establish a memory saving or a reduction in the cold queue peak.
In an additional pair of runs I sampled both binaries at 25 seconds
after launch, with 19 threads in every process. RSS moved from 113.48 to
111.47 MiB cold and 100.37 to 102.52 MiB warm. Warm queue peaks were
528,464 → 393,440 and replay completion 14.89 → 9.45 s.

As a control, I also ran one cold/warm pair per binary with the same
resource snapshots, no extra health events, `ONLINE=1`, `LIVE_RATE=25000`
and `REPLAY_CHECK_APP_STATE=1` on API CPUs 16–23 and DB CPUs 24–31.
All 23 database and HTTP checks matched per phase and both subscribers
received their notifications. Warm health completion was 2.07 → 2.04 s
when the snapshot changed just one node per region. HTTP p99 varied
(13.72 → 9.95 ms cold, 14.28 → 18.99 ms warm); this control had only
60 requests per process and overlapped other local work.

For the focused correctness checks, set `RESOURCE_HEALTH_TEST_URL` to
a disposable PostgreSQL instance. The tests use temporary tables and
exercise moves, inserts, deletes, repeated edits, failed snapshots and
notification ordering.

```sh
cargo gc test --locked -p api --lib --features tokio-worker-queues \
  websocket::resource_health:: -- --include-ignored
```

### December 23: nine regions, 2.7 million resource nodes

[Per-run results](startup.csv) on a Ryzen 9 9950X3D, Linux, optimized
development builds (Rust 1.100.1), `throughput` profile, Docker volume,
TimescaleDB 2.32.1 / PostgreSQL 18.7. Each series used one disposable
cluster. Times are medians in seconds from launch, taking the latest
completion **within each run** before computing the median.

| Build | Runs | Warm regional callbacks | Warm health | Warm map | Warm completion | Cold completion | Warm peak RSS (MiB) |
|---|---:|---:|---:|---:|---:|---:|---:|
| Before | 4 | 0.214 | 5.571 | 2.933 | 5.571 | 14.200 | 306 |
| Skip health batch wait only | 2 | 0.205 | 3.923 | 3.400 | 3.994 | 12.413 | 308 |
| After | 4 | 0.220 | 3.254 | 3.276 | 3.289 | 10.241 | 317 |

Most of the gain comes from letting a complete health snapshot end the
live batching window (default 2 s). The final build also compares stored
and incoming health once per region and starts receiving the next map
snapshot after COPY, with one map transaction at a time. Health and map
writes now overlap more. The last map commit was 0.34 s later on warm
restarts, while overall completion was 2.28 s earlier (41%). The seven
table checksums matched across all builds within each phase.

In a separate `ONLINE=1` run with the same nine regions, 124,637 recorded
transactions and two XP subscribers, both clients received a committed XP
update well before the resource writes finished:

| Warm launch to… | Before (s) | After (s) |
|---|---:|---:|
| App state ready | 0.079 | 0.081 |
| Last regional callback | 0.204 | 0.210 |
| XP notification at both clients | 0.667 | 0.447 |
| Last health commit | 5.777 | 2.573 |
| Last map commit | 3.606 | 2.662 |

The mixed run had matching checksums on all nine tables, 37,649 XP
update callbacks per phase and zero queue send errors. This is a single
pair. First-notification times varied: in the one-region online check
without resource feeds on tmpfs, both clients saw XP at 0.313 s before
and 0.392 s after. The data supports faster snapshot completion; the
effect on individual live notifications is uncertain.

Executable SHA-256 prefixes: `before` `f3013243f48a`, `timer` `e38bbe162d13`,
`after` `b9fa256e445f`. Both series used the same capture. The first
series' completion times were reconstructed from the printed database
and post-commit timestamps using the same maximum as the second series.

### What still delays a warm restart?

Measure three intervals separately: old process shutdown, new process
launch to the first useful update, and time for the last mirror to commit.
The measurements below used `b9fa256e445f`, with the old one-slot defaults.
At that point the main browser socket retried five times, five seconds
apart, and the player and username workers waited out the remainder of
a 30 s delete grace period during shutdown. The replay prints
`SIGTERM to exit seconds` separately for online and startup runs.
The `drained` timestamp also includes startup, replay and checks.

To isolate the regional admission limits, use the same capture, binary and
`throughput` profile as above. For example:

```sh
STARTUP_REGIONS=9 RESOURCE_ROWS=300000 REPLAY_PROFILE=throughput \
  REPLAY_DELAY_MS=60 REPLAY_HANDSHAKE_SLOTS=3 REPLAY_STARTUP_SLOTS=3 \
  REPLAY_WAIT_FOR_RESOURCE_HEALTH=0 \
  python api/benches/backend/service.py target/debug/bitcraft-hub-api
```

Omit the three regional overrides to use the binary's defaults. For a
delayed optional response use `REPLAY_PRESET_DELAY_MS=1000` (0–10000 ms).
The replay withholds region 14's equipment presets until the remaining
responses have been sent, then applies this delay. Compare the logged
regional readiness timestamps to `sending delayed equipment presets`;
the live burst still waits for the fixture to send all the replies.
`REPLAY_DELAY_MS`
(0–1000, default 0) delays the handshake response and the first subscription
response once each on every upstream connection, including the independent
atlas feed. This models latency with pipelined requests. It does not impose
a bandwidth limit or simulate upstream query execution.

One warm run per setting, seconds since launch, same `after` binary and
disk-backed nine-region fixture. All seven table checksums matched by phase.

| Delay (ms) | Handshakes | Snapshots | Wait for health | First region | Last region | Last health | Last atlas |
|---:|---:|---:|:---:|---:|---:|---:|---:|
| 0 | 1 | 1 | No | 0.178 | 0.219 | 3.167 | 3.403 |
| 60 | 1 | 1 | No | 0.237 | 0.755 | 3.735 | 4.227 |
| 60 | 1 | 3 | No | 0.225 | 0.674 | 3.173 | 4.565 |
| 60 | 3 | 3 | No | 0.154 | 0.362 | 3.648 | 3.886 |
| 60 | 3 | 3 | Yes | 0.156 | 2.313 | 3.082 | 4.057 |

Increasing both limits helped regional readiness under simulated latency.
The first region ready can differ between trials. Only one region had
non-resource data, so measure memory and upstream load before increasing
concurrency on a full deployment. The health worker can retain a slot
after a region is ready when `wait_for_resource_health` is enabled. The
atlas gate is independent of both settings.

With `ONLINE=1`, the same 60 ms delay and health waiting off, one further
pair measured individual region readiness and a post-commit XP notification:

| Warm launch to… | 1 handshake / 1 snapshot | 3 handshakes / 3 snapshots |
|---|---:|---:|
| Region 14 ready | 0.232 s | 0.236 s |
| Last region ready | 0.742 s | 0.359 s |
| XP notification at both clients | 0.984 s | 0.674 s |
| Last observed database work | 3.229 s | 3.109 s |
| Separately: SIGTERM to exit | 25.049 s | 25.008 s |

Both runs had 37,649 XP update callbacks, zero queue errors and matching
checksums for all nine tables in each phase. The replay subscribes its
clients and sends live input **after all regions are ready**. In the API
itself, region 14 could already serve its own live traffic at nearly the
same time with either setting. Cold notifications took 0.900 and 1.071 s,
respectively. These are exploratory timings with variable disk latency
and other local profiling work; they do not establish a general speedup
for an individual subscriber.

In the zero-delay run, the process reached `Starting up server` at 16 ms,
finished its migration check at 21 ms and reached `App state ready` at
78 ms. The latter gates HTTP serving and subscriptions. Handshakes overlap
the cache load; the atlas connection starts after that load. The old build
waited for the main subscription and all optional outcomes (equipment presets,
activity, stats and character stats). A delayed optional response could hold
a slot even after the main response arrived. The server filters affected
player deltas until regional readiness. The old global driver also awaited
empire persistence before advancing to the next message. This
fixture has no global feed. A failed regional or global connection incurs
a 15–45 s first retry delay, increasing to at most 60 s on later failures.
The atlas feed retries after 15 s. These delays apply only on failure.

In a separate fault injection test (three regions, 256 resource rows each,
tmpfs), the replay held region 14's equipment preset response for one
second after sending its main response. With one handshake and one
snapshot slot, region 14's health committed at 0.366 s, but all three
regions still reported `syncing` at 0.692 s. Regions 15 and 16 became
ready at 1.184 and 1.225 s. With three snapshot slots and the same
handshake limit, those two were ready by 0.130 s while region 14 waited.
There was no application deadline on `optional.finish()`. An explicit
subscription error resolved the wait; a missing response on a working
connection could hold a slot indefinitely.

### PostgreSQL work after regional readiness (before the follow-up changes)

In the nine-region zero-delay run the atlas transactions took 3.31 s in
total, including 0.55 s in COPY, 0.34 s indexing, 0.23 s analyzing,
0.70 s comparing, 0.35 s pruning and 0.86 s in notification and commit.
The 2.25 s of cumulative writer wait overlapped these transactions. Health
reconciliation ran concurrently for 2.98 s; `pg_stat_statements` attributed
0.45 s to COPY, 0.33 s to indexing, 0.15 s to analyzing and 0.87 s to
comparison. Do not add these two workers' totals to estimate wall time.

* **Vaults:** With two regions and just 256 resources each, three of four
  disk-backed warm runs ended with `packed_vaults` executing for a total of
  2.99–3.08 s. In one, health and atlas finished by 0.540 s and the vault
  query finished at 3.346 s. A controlled repeat on tmpfs with automatic
  analysis disabled for this table in the disposable database isolated
  the plan change. Without statistics, PostgreSQL combined the entity and
  region indexes for each vault. `EXPLAIN ANALYZE` on 256 vaults showed
  the region index returning 223,331 entries **256 times**. With
  `ANALYZE vault_state_collectibles` between the cold and warm runs, the
  inner query used the primary key alone. Median comparison time fell
  from 3.113 to 0.113 s; warm completion fell from 3.487 to 0.593 s
  (two runs each, all seven checksums matched). This matters after a bulk
  load or restore. Check planner statistics before assuming it happens
  on an established database. In the nine-region slot experiment, the
  corresponding vault reads took just 56–87 ms. The location comparisons
  took 540–626 ms and inventory reads took 163–261 ms, summed across
  queries that can run concurrently.
* **Pruning:** In the regional comparisons above, the nine atlas deletes
  took 0.35–1.22 s in total even though the fixture moves one node per
  region and removes none. A separate SQL experiment reproduced a slow
  plan by analyzing after loading only the first region. For the last
  region PostgreSQL estimated one row, visited all 300,000 and scanned
  the one-row diff 300,000 times (173 ms). An additional uncorrelated
  `EXISTS` check for any deletion in the diff skipped the join (0.032 ms).
  With fresh statistics the unmodified query already took under 0.1 ms.
  The slow plan is one possible explanation for the variation in the
  replay. Test sparse and large deletions as well as unchanged regions
  before adopting the extra check.
* **Region existence checks:** The health and atlas `EXISTS` queries can
  choose sequential scans even with current statistics. In an isolated SQL
  test on 2.7 million rows ordered by region, with synchronized scans off,
  looking for the final region skipped 2.4 million rows on each table
  (66 and 69 ms). Selecting the first region `>= $1 ORDER BY region LIMIT 1`
  and testing it for equality used the existing indexes (0.044 ms each).
  These are single-query measurements. Check the absent-region case and
  compare full replays before changing either writer.
* **Migration:** In the two-region disk-backed fixture, rolling back just
  `m20261223_000001_atlas_building` in the disposable database before warm
  launch raised the startup migration interval from about 5 ms to 171 and
  475 ms. The backfill joined 442,811 locations with 12,182 buildings,
  materializing 8,706 rows. Trigger installation holds locks that block
  writes on both sources through commit. The final index drop requires a
  stronger lock. Production table sizes and lock waits can differ.

Useful read-only checks after a bulk load:

```sql
SELECT relname, n_live_tup, n_mod_since_analyze, last_analyze, last_autoanalyze
FROM pg_stat_user_tables
WHERE relname IN ('vault_state_collectibles', 'resource_health_state', 'atlas_resource_entry');
```

Confirm a slow plan with execution statistics before scheduling maintenance.
The benchmark runs migrations and other database experiments only against
its own disposable cluster.

### Follow-up: live restart comparison

The [per-run measurements](startup-live.csv) compare the previous optimized
build (`b9fa256e445f`) with the follow-up (`15f2d0ab9da2`), using each
build's defaults. Both include the earlier health batching and atlas
changes. With `XP_WIRE` and `XP_SUBSCRIBER` set, run:

```sh
ONLINE=1 REPLAY_DELAY_MS=60 STARTUP_REGIONS=9 RESOURCE_ROWS=300000 \
  REPLAY_PROFILE=throughput python api/benches/backend/service.py \
  --series "$OLD" "$NEW" "$NEW" "$OLD"
```

Medians across two warm launches per build, including the recorded
124,637 transactions. Times start at process launch, except shutdown.

| Measurement | Previous | Follow-up |
|---|---:|---:|
| App state ready | 0.079 s | 0.070 s |
| Region 14 ready | 0.230 s | 0.242 s |
| All regions ready | 0.739 s | 0.367 s |
| Post-commit XP message at both clients | 1.245 s | 0.610 s |
| Last health commit | 3.722 s | 2.450 s |
| Last atlas commit | 3.699 s | 2.576 s |
| Last observed database work | 3.788 s | 2.576 s |
| Peak API RSS | 334 MiB | 349 MiB |
| Separately: SIGTERM to exit | 24.480 s | 0.032 s |

All nine checksums matched by phase, with 37,649 XP callbacks and zero
queue errors per phase. Warm atlas setup fell from 292–448 ms to 27 ms
summed across nine regions. Atlas pruning already took at most 1 ms in
this series. Cold completion was 11.362 s and 10.203 s respectively.

The clients subscribe and the burst starts after **all** regions are
ready. Region 14 itself was about 12 ms later in this small sample.
Disk latency and other local testing varied, and eight regions contained
only resource data. Check peak memory and upstream load with full regions.
SIGTERM comes after the replay reaches quiet; production may have more
work left to drain. The replay does not measure a browser or an orchestrator.

For a separate snapshot-only comparison, omit `ONLINE` and `REPLAY_DELAY_MS`
and reverse the order to new/old/old/new. On the same nine-region disk
profile, warm completion went from 3.170 s (2.871, 3.468) to 2.243 s
(2.192, 2.293). Cold completion went **up** from 9.000 s (9.097, 8.902)
to 9.401 s (9.579, 9.223). All seven checksums matched by phase. The
benefit was more consistent on restarts with existing data.

### Follow-up tests: transfer grace, optional snapshots and global sync

The follow-up build (`15f2d0ab9da2`) uses three handshake and three snapshot
slots by default. It requests core data first. The global and regional
tests below use local servers and disposable PostgreSQL databases.

* **Shutdown and restart:** A separate test added a player and username
  missing from the recorded source snapshot. Both were still in PostgreSQL
  after a graceful stop during the transfer window (102 ms to exit).
  They remained at 29 seconds after relaunch and were both gone at 32
  seconds. A real destination update can cancel either pending deletion.
  Until a complete source snapshot arrives, a retained row may be stale.
* **Optional response:** On tmpfs with three regions, 256 resources each,
  both slot limits set to one and `REPLAY_PRESET_DELAY_MS=1000`, last
  warm readiness fell from 1.217 s to 0.149 s. The replay sent the withheld
  response at 1.128 s on the new build. All seven checksums matched by phase.
* **Vault plans:** On the two-region tmpfs fixture with automatic analysis
  disabled on the vault table, the three warm `packed_vaults` reads took
  2.957 s before and 0.130 s after. The new inner scan looked up each
  entity by primary key, then filtered its region before applying the row
  limit. With manual `ANALYZE` after loading, the times were 0.135 and
  0.162 s respectively. One run per condition; all seven checksums matched.
  The benefit is avoiding the slow plan when statistics are missing.
* **Global writer:** A separate loopback test sent empty directory, empire
  and shared snapshots in that order, with an empty regional feed. An
  exclusive lock on `empire_state` blocked one PostgreSQL session for
  about 0.7 s. On warm launch the earlier build dispatched shared tables
  at 0.834 s, just after persisting empires at 0.833 s. The new build
  dispatched them at 0.172 s and persisted empires at 0.837 s. This
  checks the order under a forced stall. The queue is bounded, so sustained
  empire traffic can still slow the reader. These are synthetic messages,
  with no production global throughput measurement.

## Snapshot memory

The [per-run memory results](snapshot-memory.csv) compare the optimized
restart build (`15f2d0ab9da2`) with the memory changes (`42b401e80b31`).
Both are optimized development binaries using mimalloc and the same three
regional startup slots. Set `XP_WIRE` and `XP_SUBSCRIBER` as above.

```sh
nine_regions() {
  ONLINE=1 REPLAY_DELAY_MS=60 STARTUP_REGIONS=9 RESOURCE_ROWS=300000 \
    REPLAY_PROFILE=throughput REPLAY_DOCKER_ALLOCATOR=1 REPLAY_CHECK_DESCRIPTIONS=1 \
    python api/benches/backend/service.py --series "$@"
}
nine_regions "$OLD" "$NEW" "$NEW" "$OLD" "$NEW" "$OLD" "$OLD" "$NEW"
nine_regions "$NEW" "$OLD" "$OLD" "$NEW"

paced() {
  ONLINE=1 LIVE_RATE=25000 LIVE_PASSES=3 REPLAY_PROFILE=throughput \
    REPLAY_TMPFS=1 API_CPUS=16-23 DB_CPUS=24-31 REPLAY_DOCKER_ALLOCATOR=1 \
    python api/benches/backend/service.py --series "$@"
}
paced "$NEW" "$OLD" "$OLD" "$NEW"
paced "$OLD" "$NEW" "$NEW" "$OLD"
```

`REPLAY_DOCKER_ALLOCATOR=1` passes `MIMALLOC_ALLOW_THP=0` and
`MIMALLOC_PURGE_DELAY=0` to the server. These already ship in the API
image. The replay normally clears the child environment, so earlier timing
tables used native allocator defaults. In one separate nine-region pair on
the **same restart binary**, warm RSS late in the quiet interval was 410 MiB
with native defaults and 150 MiB with the image settings. Both sides of the
code comparison below use the image settings.

The `quiet threads` sample follows at least 2.3 seconds of database
inactivity, before shutdown. Peak, current and anonymous RSS are Linux
`VmHWM`, `VmRSS` and `RssAnon` for the API process, in KiB in the logs and
MiB in the CSV. These exclude PostgreSQL and the load generator. The
multi-pass paced run also samples RSS after sending each pass.

For a longer check of `process_resident_memory_bytes`, set `ONLINE=1`
and `REPLAY_SETTLE_SECONDS=30` (maximum 600). The harness keeps the
subscribers connected and samples the API every five seconds after the
DB and optional HTTP checks. Each sample includes the exported RSS,
`/proc` total, anonymous, file and shared RSS in bytes, connection pool
size and estimated queue depth. Paced multi-pass runs also sample these
at pass boundaries. The extra scrapes can affect timing. Older builds
report the previous scrape's process metrics.

With `STARTUP_REGIONS=2` through `9`, `REPLAY_TILE_ROWS=300000` adds
300,000 claimed and paved cells per synthetic region (maximum 500,000).
This exercises the steady-state road and claim indexes in addition to
the atlas resource feed. The harness checks the additional database rows,
the first row of road materials (up to 128 cells) and claim borders
separately for every synthetic region. These regions use dense entity IDs,
four materials, shared coordinates across regions and no live edits. Keep
the default `REPLAY_TILE_ROWS=0` when reproducing earlier measurements.

`REPLAY_GENERIC_COLLECT` optionally overrides mimalloc's generic collection
interval for this replay only. The image uses the library default (10,000
in v3.7.0). The [RSS follow-up](heap-batches.md#resident-memory-follow-up)
compares a shorter interval and documents the burst throughput trade-off.

The nine-region workload uses a Docker volume, 2.7 million synthetic
resource nodes and a burst of 124,637 recorded transactions. Only region
14 has recorded non-resource data. `REPLAY_CHECK_DESCRIPTIONS=1` adds
counts and checksums for six description tables to `check_snapshots`.
The separate one-region run uses tmpfs and sends 373,911 transactions in
about 15 seconds. The CSV numbers the two series per workload consecutively and
reports both launch-to-XP and subscription-to-XP for the slower socket.
The paced runs overlapped part of the nine-region test on separate
logical CPUs sharing the same host. Timing also varies with WAL syncs,
other local work and TCP subscription delays. Compare within each workload.

### Nine-region results

Medians of six launches per build and phase. Cold starts with migrated
empty tables. Warm restarts use the data from that run's cold phase.

| API measurement | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Peak RSS (MiB) | 413.0 | 257.8 | 232.0 | 208.1 |
| Quiet RSS (MiB) | 172.4 | 163.1 | 154.4 | 148.6 |
| Quiet anonymous RSS (MiB) | 130.0 | 120.6 | 112.2 | 106.0 |
| Last regional callback (s) | 0.372 | 0.370 | 0.407 | 0.405 |
| Post-commit XP at both clients (s) | 1.656 | 1.412 | 0.800 | 0.645 |
| All XP callbacks received (s) | 0.708 | 0.645 | 0.656 | 0.702 |
| Last observed database work (s) | 10.321 | 10.616 | 3.389 | 3.258 |
| API CPU (s) | 1.810 | 1.635 | 1.615 | 1.655 |
| HTTP p95 (ms) | 3.91 | 5.69 | 5.30 | 5.20 |
| HTTP p99 (ms) | 6.48 | 14.30 | 5.88 | 6.94 |

Cold peaks fell 38% (405–450 MiB to 245–265 MiB). Cold completion took
0.295 s longer, with a large spread in the baseline (9.5–14.7 s). Warm
peaks fell 10% with overlapping ranges (214–240 MiB to 196–228 MiB).
The warm launch delivered the first committed XP earlier, but took 46 ms
longer to receive the entire burst and used 40 ms more API CPU. HTTP tail
times rose, particularly during cold starts. There were only 60 requests
per phase, so p99 is the slowest request. Cold payloads can differ while
catalogs are loading.

All 15 checksums matched by phase, including the six description tables.
Each run received 37,649 XP callbacks per phase, with no queue errors.
XP event checksums cover the payload fields described under
[online comparisons](#online-comparisons). Claim attribution varied between
runs of the same build because movement and XP progress independently.
The CSV reports cumulative claim and unknown counts separately.

### Paced results

Medians of four launches per build and phase, including both run orders:

| API measurement | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Peak RSS (MiB) | 332.1 | 185.0 | 168.8 | 169.9 |
| RSS after sending pass 3 (MiB) | 147.2 | 130.7 | 124.1 | 118.6 |
| Quiet RSS (MiB) | 147.4 | 131.2 | 124.7 | 119.6 |
| Post-commit XP from launch (s) | 0.691 | 0.676 | 0.700 | 0.745 |
| Post-commit XP from subscription (s) | 0.444 | 0.443 | 0.441 | 0.456 |
| Last observed database work (s) | 15.327 | 15.327 | 15.354 | 15.353 |

Every phase received 112,947 XP callbacks, with no queue errors and matching
checksums for all six online comparisons by phase. Both builds kept up at
25,000 transactions/s. The warm XP difference from launch reversed between
series (+84 ms and −50 ms); arrival after subscription was 16 ms later
across both series. This short feed checks for backlog during startup.
It cannot establish long-term memory use or production throughput.

### What changed

* The shared comparison worker streams saved rows, records matches and
  keeps only changed incoming rows for writes. Large generic SeaORM writes
  build up to 256 rows at once under one transaction per comparison batch.
  Duplicate changed keys retain single-statement conflict handling. This
  bounds simultaneous SQL construction for ordinary snapshots, with extra
  database round trips when many rows change.
* A pending location now uses 32 bytes on this host. A full 150,000-row
  vector requests 4.58 MiB, down from a 262,144-slot vector of 48-byte
  models (12 MiB). Parallel writes borrow disjoint slices, SQLx binds
  directly from those rows, and the worker releases its large lookup map
  after each snapshot. Binary COPY for locations and vaults sends up to
  4,096 rows per buffer within the same statement. A conflict still rolls
  back the whole COPY before the upsert retry.
* Location and health blocks store uniform columns once, with checked
  narrow and full-width alternatives. The synthetic health feed is nearly
  uniform, so this part of the saving depends on the real health distribution.

For the subsequent [AppState comparison](app-state.md), add
`REPLAY_CHECK_APP_STATE=1` to an online replay. After the quiet sample, it
times a complete JSON catalog read and reports content digests for that
catalog and the subscriber's player data. Omit `FRONTEND=1` to measure
the first request to `/recipes/get_all`. Add `REPLAY_STEADY_HTTP=1` with
`REPLAY_CHECK_APP_STATE=1` to repeat the paginated and status request mix
after database activity settles (two clients, 600 requests each).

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

For an experiment with a separate Tokio runtime, pass a single
`SYNC_THREADS` value or one per executable in run order. `shared` omits
the setting and uses the server default. Positive counts configure the
upstream runtime; the HTTP runtime keeps the same CPUs in every run.
See [sync scheduling results](sync-threads.md) for the comparison.

```sh
API=target/debug/bitcraft-hub-api
REPLAY_PROFILE=throughput REPLAY_TMPFS=1 ONLINE=1 LIVE_PASSES=5 FRONTEND=1 \
  SYNC_THREADS=shared,1,2,2,1,shared python api/benches/backend/service.py \
  --series "$API" "$API" "$API" "$API" "$API" "$API"
```

`REPLAY_TMPFS=1` mounts a 4 GiB tmpfs at the disposable container's
PostgreSQL data directory to reduce the effect of host disk contention.
This storage is **non-durable**, even though the PostgreSQL settings
`fsync` and `synchronous_commit` stay on. Keep these timing results
separate from Docker volume runs. The default uses a Docker volume.

Set `LIVE_RATE=25000` to pace the live feed at 25,000 transaction frames
per second in roughly 5 ms groups after the snapshots. This is a synthetic
rate, independent of the original capture timing. The default (`0`) sends
each pass as fast as the socket accepts it. Compare like rates: a paced
run includes time waiting for the sender. Check receipt of the last XP
callback relative to the end of the send as well as total elapsed time.

On Linux, `subscribed threads` and `quiet threads` report live thread
counts, cumulative voluntary (`switches`) and involuntary (`preemptions`)
context switches, [process memory](#snapshot-memory) and scheduler CPU time by
thread name. These totals exclude threads that already exited; CPU by name
requires `/proc/PID/task/TID/schedstat`. Use `API CPU seconds` for process
CPU and compare with the same API and PostgreSQL affinities. Thread names
can include both Tokio workers and blocking tasks. `queued~` sums worker
input sends minus receives and failed sends at each sample. Counters can
change during collection; this misses peaks between samples, SDK queues,
in-flight processing and pending database writes.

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
  order, at maximum speed by default, with original compression. This changes their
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
Without `STARTUP_REGIONS` this tests one region and a finite burst. It
does not cover the separate global database, map resource synchronization,
real Internet latency, steady-state capacity across all regions, or every
HTTP route.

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
