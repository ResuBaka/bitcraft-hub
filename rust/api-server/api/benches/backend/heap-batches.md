# API allocation and batch costs — 2026-12-24

The baseline already includes the [road and passive-craft fixes](heap-retention.md).
The [resident memory follow-up](#resident-memory-follow-up) covers why
these initial results did not predict the observed post-restart increase.
The following changes target separate costs:

* **Claim join:** reuse the signed coordinate packing during staging. A hash
  bucket's key and value occupy 24 bytes instead of 32; a location buffered
  before the claims arrive occupies 16 instead of 24. A side map holds
  out-of-range coordinates by entity. Missing locations, interiors and all
  four billion packed keys are distinct. With 524,288 buckets the staging
  allocation falls from 16.50 to 12.50 MiB. The published index is unchanged.
  A region with many out-of-range positions can spend more on the side map.
* **Incomplete snapshots:** if either side of the join was absent after
  the SDK poll dispatched all callbacks, discard the temporary storage.
  Ignore tile edits until the region resets. Overworld ownership stays
  `Unknown`, planner tiles stay unavailable and independent interior lookups
  continue to work. A pair of explicitly empty callbacks still builds a
  working index that accepts live edits. Regressions cover both missing
  sides, 5,000 subsequent edits, reconnect and the two callback orders.
* **Item descriptions:** encode a changed batch directly into one JSON
  string, with PostgreSQL converting the records to the table's column
  types. Only the item model uses this path; it has scalar fields and a
  string enum. This avoids building an expression and bind for each cell.
  Reconciliation still compares the same batches and publishes the catalog
  after all writes succeed. Each changed batch is one atomic statement.
* **Snapshot reads and deletes:** use an integer or bigint array for key
  membership on eight catalog tables and deployables. SQL and parameter
  counts stay fixed across full and partial batches.
* **Live writes:** player, traveler task and deployable workers use their
  existing array statements. This also removes the `RETURNING` rows, the
  parallel vector of player IDs that grew on every repeat, and duplicate
  ID copies for deletes. The player worker carries forward the pending
  sign-in timestamp and keeps deletion scoped to the source region.
  Deployable appearance overrides remain insert-only.
* **Craft events:** keep the large receive buffer while rows are waiting.
  When caught up, a vector above 1,000 slots shrinks to the normal 500.
  A later burst may allocate again. Flush deadlines and retry order are
  unchanged.

## Heaptrack

Follow the [retention replay instructions](heap-retention.md#reproduce).
Each cell is one new process. The one-region replay has five passes of
124,637 recorded transactions, and the nine-region variant has three
passes plus 300,000 synthetic resources per region. Only one region has
recorded player traffic. Both include 60 reconnects and 15 seconds idle.
Use `REPLAY_CHECK_DESCRIPTIONS=1` for the additional regional checks.

| One region | Cold before → after | Warm before → after |
|---|---:|---:|
| Startup allocation calls | 2,719,099 → 2,576,288 | 1,594,282 → 1,594,142 |
| Startup requested MiB | 932.96 → 906.55 | 633.28 → 618.85 |
| Simultaneous peak MiB | 109.32 → 111.15 | 121.08 → 117.40 |
| Startup live MiB | 26.21 → 25.71 | 27.39 → 26.31 |
| After pass 1 MiB | 28.04 → 27.24 | 28.43 → 27.15 |
| After pass 5 MiB | 28.97 → 27.93 | 29.47 → 27.80 |
| Idle live MiB | 28.97 → 27.93 | 29.40 → 27.71 |
| Exit live MiB | 1.07 → 1.07 | 0.94 → 0.94 |
| Total allocation calls | 12,505,096 → 12,436,262 | 11,339,657 → 11,347,353 |
| Total requested MiB | 2,848.31 → 2,825.66 | 2,599.12 → 2,580.91 |

Cold startup used **142,811 fewer allocation calls**. The warm replay
already skipped most item writes. Its overall call count was essentially
flat (+0.07%); time-dependent batching and repeated metrics scrapes also
affect those totals. Peak overlap varied, including a higher one-region
cold peak. Both one-region runs had already released the temporary claim
join by the time they reached their maximum.

Across the whole cold replay, allocations with `items/bitcraft.rs` on
the stack dropped from 182,613 to 39,658 calls and 51.82 to 29.09 MiB
requested. Player worker stacks fell from 68,295 to 58,399 calls cold
and 46,295 to 33,408 warm. These totals count allocation events, including
short-lived objects. The largest remaining catalog opportunity is crafting
recipes: 1.31 million calls and 197.88 MiB requested cold. The recipe
model includes nullable values, variable-length integer arrays and nested
JSON with floating-point quantities. A new writer needs separate checks
for those database representations.

Idle bytes attributed to SQLx parameter resolution and statement cache
insertion fell from 5.36 to 4.18 MiB cold and 2.45 to 0.78 MiB warm.
These are sums of unambiguous records with `connection/resolve.rs:71` or
`statement_cache.rs:36` on their allocation stacks. Live heap still rose
about 0.68 MiB cold and 0.65 MiB warm from pass one to five. Other variable
statements, such as claim and username upserts, remain candidates.

| Nine regions | Cold before → after | Warm before → after |
|---|---:|---:|
| Startup allocation calls | 2,753,965 → 2,601,955 | 1,620,323 → 1,620,535 |
| Startup requested MiB | 1,458.45 → 1,429.85 | 1,157.28 → 1,142.35 |
| Simultaneous peak MiB | 133.60 → 132.44 | 139.44 → 135.45 |
| Startup live MiB | 26.98 → 26.34 | 28.16 → 27.53 |
| After pass 3 MiB | 32.52 → 29.01 | 33.24 → 29.50 |
| Idle live MiB | 32.53 → 29.07 | 33.20 → 29.46 |
| Exit live MiB | 1.72 → 1.97 | 1.90 → 1.80 |
| Total allocation calls | 8,978,757 → 8,722,823 | 7,657,046 → 7,631,192 |
| Total requested MiB | 2,738.48 → 2,687.53 | 2,435.10 → 2,415.77 |

Both warm nine-region peaks caught the join: the hash table went from
17,301,520 to 13,107,216 bytes while the coordinate sort vector stayed
at 10,335,096 bytes. Both nine-region baselines retained a 2,688,000-byte
craft event vector at idle. Both changed runs held 84,000 bytes. By
contrast, the one-region runs all retained 168,000 bytes in that vector.
The saving depends on the backlog. The larger cold exit residual includes
0.23 MiB of ambiguous records versus 0.08 MiB before.

These captures used release `system-allocator` binaries `ddf80c44998a`
and `97240f6ce63f` (SHA-256 prefixes). The complete-snapshot comparison
preceded the separate missing-table safeguard below. Every run drained
and delivered two subscribed messages per pass. The replay now checks
player, traveler task, deployable and eight catalog tables in addition to
the previous seven table and event digests. Compare each cold or warm
result with the same workload and pacing: the 30-second player transfer
grace expired during the five-pass Heaptrack runs (1,407 players), while
the uninstrumented bursts ended earlier (1,409).

## Missing claim table

Set `REPLAY_OMIT_CLAIM_TILES=1 LIVE_PASSES=1` in the one-region Heaptrack
command. The adapter removes just the initial `claim_tile_state` block;
the existing location snapshot, interior tables and live transactions
are still delivered. The change only affects an incomplete join. Do not
add the conditional saving to the complete-snapshot figures above.

The original join kept a **10,677,984-byte location vector** in both
processes and could continue appending live edits. In the final build
(`38b010e1b44d`) the vector disappeared. All claim-location stack
allocations together fell from 10,750,708 to 72,532 bytes at idle. Total
idle live heap fell from 33.52 to 21.78 MiB cold and 33.29 to 21.18 MiB
warm, including the other changes and run-to-run variation. The cold
baseline also included 0.63 MiB of ambiguous records. Database digests,
recipe and profile responses and XP attribution matched. Of 37,649 XP
events in one pass, 37,279 stayed unknown and 370 carried a claim.

## Normal allocator

The final series used optimized development builds `1b6d234da3ce` and
`9d07ce5edcfc`, mimalloc with the image's allocator settings, one region
and five unpaced passes. Run with the private fixture variables from
[service replay](service.md) and saved old/new binary paths:

```sh
ONLINE=1 REPLAY_CHECK_APP_STATE=1 REPLAY_DOCKER_ALLOCATOR=1 \
  REPLAY_TMPFS=1 LIVE_PASSES=5 API_CPUS=16-23 DB_CPUS=24-31 \
  python api/benches/backend/service.py --series \
  "$old" "$new" "$new" "$old" "$new" "$old" "$old" "$new"
```

Medians of four processes per cell. All 16 drained and delivered both
WebSocket notifications. All 18 database/payload checks and both HTTP
digests matched within each mode. A preliminary series overlapping
compilation was excluded from these timings.

| Measurement | Cold before → after | Warm before → after |
|---|---:|---:|
| Quiet RSS, MiB | 164.61 → 157.61 | 133.09 → 131.03 |
| Quiet anonymous RSS, MiB | 118.59 → 111.81 | 87.34 → 85.11 |
| High-water RSS, MiB | 263.99 → 264.04 | 173.00 → 170.16 |
| API CPU, seconds | 3.635 → 3.625 | 3.685 → 3.655 |
| Last DB statement, seconds from launch | 1.531 → 1.544 | 1.200 → 1.192 |
| HTTP p50, ms | 1.98 → 1.90 | 1.73 → 1.65 |
| HTTP p95, ms | 5.30 → 5.06 | 6.14 → 5.12 |
| HTTP p99, ms | 7.80 → 8.31 | 9.59 → 7.61 |

Overall CPU and DB completion times were close. The HTTP tail was mixed,
and cold peak RSS ranged from 239 to 296 MiB after the changes. RSS
includes allocator pages, mappings and stacks. It is measured during a
different traffic schedule from the paused Heaptrack captures.

## Resident memory follow-up

The reported `process_resident_memory_bytes` plateau rose by about
20 MB. The earlier short replays omitted paved tiles entirely, and only
one region had claims. The earlier missing-table saving does not apply
to a region with paving. Neither the old deployed binary nor per-component
production measurements were available for a matched comparison.

I ran the executable extracted from the local API image (binary SHA-256
prefix `0515c59f61db`) with the image's allocator environment on loopback.
At 18,000 recorded frames/s, eight passes lasted about 55 seconds. With
the original resource-only synthetic regions, warm Linux RSS was 102.6 MiB
after pass one, 103.4 MiB after pass eight and 103.3 MiB after 15 seconds
of quiet. The last sample included 65.6 MiB anonymous and 37.7 MiB file and
shared memory combined. These executables ran from tmpfs, which can move
executable pages into `RssShmem`. Worker queues were empty at each sampled pass.
Disabling the SQLx statement cache in a separate run left 106.4 MiB
resident at the end of the warm phase. That single comparison does not
support disabling it.

The exporter collected process statistics after rendering the response.
That delayed the reported value by one scrape, which can move the apparent
time of the peak. It cannot explain a persistent increase. The handler
now collects before rendering, appends the remaining metrics to the same
buffer and reports the [Linux RSS breakdown and road index sizes](../../../scripts/README.md).

### Populated roads

The paving lookup used 12 bytes per sorted entry. A 16-bit offset plus
the high 48 ID bits in the page key preserves every entity ID. Reusing the
chunk material dictionary brings the entry to 8 bytes including coordinates.
All 65,536 dictionary slots are usable; additional types have overrides by
entity. Page tables can grow on sparse IDs. The 4-byte difference per entry
is a payload saving; RSS also depends on page capacities and the allocator.

In a separate release-mode probe, eight regions each used the 430,629
recorded claim IDs for **synthetic paving** with eight signed materials
and generated coordinates. The page count rose from 429 to 815 per region.
Median Linux anonymous RSS after the joins was 82.74 MiB before and
67.84 MiB after, including the input rows (four processes per build,
ABBA then BAAB). The probe checked
every material and location after moving, changing, deleting and reinserting
every 101st entry. Real paving density and material counts are unknown.

### Full-server measurements

The two comparisons isolate the road change and mimalloc collection.
Each used four cold/warm pairs in ABBA order, one region with recorded
traffic, eight with synthetic claims and roads, and all nine with synthetic
resources. Each process took four passes of 124,637 frames at 30,000/s
and 240 HTTP requests during ingestion. The last measurement followed
the database quiet check, map and catalog requests and five more seconds
with the two subscribers connected. Start in `rust/api-server` with the
private fixture variables described in [service.md](service.md):

```sh
ONLINE=1 REPLAY_TMPFS=1 REPLAY_PROFILE=throughput REPLAY_CHECK_APP_STATE=1 \
  REPLAY_DOCKER_ALLOCATOR=1 REPLAY_GENERIC_COLLECT=10000 \
  STARTUP_REGIONS=9 RESOURCE_ROWS=300000 REPLAY_TILE_ROWS=300000 \
  LIVE_RATE=30000 LIVE_PASSES=4 REPLAY_SETTLE_SECONDS=5 \
  API_CPUS=16-23 DB_CPUS=24-31 python api/benches/backend/service.py \
  --series "$before" "$after" "$after" "$before"
```

The optimized development builds `5bed540dd3ef` and `cdff46ceab4e`
both included the scrape-order fix and used the original allocator
settings. They differ in the road index. Each process held 2.4 million
synthetic road entries (9.16 MiB less payload). Median measurements:

| Road index comparison | Cold before → after | Warm before → after |
|---|---:|---:|
| Final `process_resident_memory_bytes`, MiB | 189.06 → 177.33 | 177.82 → 168.56 |
| Final `/proc` RSS, MiB | 189.97 → 178.18 | 178.67 → 169.98 |
| Final anonymous RSS, MiB | 147.64 → 135.63 | 136.29 → 127.30 |
| Peak RSS, MiB | 353.70 → 352.38 | 322.19 → 323.65 |
| API CPU, seconds | 6.05 → 5.49 | 5.95 → 6.15 |
| HTTP p99, ms | 15.08 → 10.70 | 9.76 → 11.31 |

All eight processes drained with matching database and HTTP checks.
The exporter samples before writing the body, while `/proc` is read by
the client after the scrape. Warm peak RSS and p99 rose in this small
sample. The two comparisons ran on separate logical CPUs on the same
machine; neither establishes a production speed change.

For the allocator comparison, use the same release executable throughout
on API CPUs 0–7 and DB CPUs 8–15, alternating `REPLAY_GENERIC_COLLECT`
between 10000 (A) and 1000 (B). This controls how often a thread checks
for empty pages on the generic allocation path. It operates independently
of `MIMALLOC_PURGE_DELAY=0`, which applies once pages are available to purge.
The release image's median final `/proc` RSS was 185.96 → 179.34 MiB cold
and 173.74 → 169.77 MiB warm. Warm anonymous RSS was 136.08 → 132.35 MiB.
Queue estimates were zero at quiet and all 23 database/response digests
matched in each mode. The runs overlapped other local work, including
compilation. Each median has only two observations; timing differences
and small changes in peak RSS are uncertain.

I kept the image's default collection interval. In a separate five-pass,
unpaced, one-region BAAB trial of the same release executable, 1000 reduced
warm quiet RSS from 118.70 to 114.19 MiB, but warm API CPU rose from 3.245
to 3.360 seconds and concurrent HTTP p99 from 8.22 to 9.62 ms. Cold peak
RSS rose from 219.28 to 229.72 MiB. The smaller interval can be tried
locally with `REPLAY_GENERIC_COLLECT=1000`. Do not add these savings to
the road comparison.

Finally, I checked the build with road gauges (`3b7dd93bf1eb`) using five
passes at 20,000 frames/s and `REPLAY_SETTLE_SECONDS=15`. After each pass
and throughout warm settling, the gauges reported 2,400,000 entries and
19,200,000 page bytes. With the default allocator settings, the warm
exported RSS was 171.45 MiB at the end; `/proc` showed 171.91 MiB,
including 125.73 MiB anonymous. The same 23 checks matched the control
in both phases. This build ran from disk. Compare the paired results
above for the effect of the road change. These replays cannot attribute
the production step or predict RSS with a different road population.

## Focused checks

The ignored `profile_claim_index_initial_join` benchmark ran six times per
build in ABBA order on CPU 5 (optimized test profile). At 365,667 claims
and as many unrelated locations, median join times were 38.14 → 38.45 ms
and 34.43 → 35.00 ms for relative IDs (claims or locations first), and
43.71 → 44.66 ms and 44.94 → 43.97 ms for full IDs. With 30,000 claims and
1.5 million unrelated locations they were 11.82 → 11.60 ms and 12.58 →
12.55 ms. All six cases retained identical final index sizes.

The ignored `websocket::snapshot_write::replay` tests use a private
PostgreSQL schema per table. Each inserts 12,019 rows and then updates
them, validating every typed row and comparing canonical database digests
between writers. Run `item_rows`, `deployable_rows`, `player_rows` and
`traveler_rows` with `SNAPSHOT_WRITER_TEST_URL` set to a disposable database
and `SNAPSHOT_WRITER_BASELINE=1` for the previous ORM writer or `0` for
the new one. Use `--ignored --test-threads=1 --nocapture`.

| Median writer time, ms | Insert before → after | Update before → after |
|---|---:|---:|
| Items | 271 → 213 | 228 → 213 |
| Players | 320 → 213 | 373 → 218 |
| Traveler tasks | 247 → 114 | 214 → 128 |
| Deployables | 176 → 148 | 189 → 171 |

Four processes per writer (ABBA, BAAB), with the test pinned to CPUs 0–3
and disposable TimescaleDB on 8–11 using tmpfs. All digests matched.
Times varied substantially with other local work. These are isolated bulk
writer comparisons: the ORM microbenchmark uses full batches, the old item
snapshot worker split large writes into 256-row statements in a transaction,
and live batches are usually smaller. The deployable test includes an
oversized nickname and uses the byte-limited snapshot wrapper around the
same statement. The live worker keeps one atomic statement per flush.
