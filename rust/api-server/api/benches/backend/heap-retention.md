# API live heap and retention — 2026-12-24

After five passes over the same region, the idle heap fell from **40.15 to
28.95 MiB cold** and **40.61 to 29.32 MiB warm**. Two changes explain most
of the difference. The larger one depends on a missing table in this replay.
These numbers describe a local recording, not the footprint of a production
region with a populated road network.

The [next comparison](heap-batches.md) starts with these two fixes in
place and measures allocation calls, setup and idle heap, and write time.

## What stayed alive

* **Road join.** The recording supplies locations but omits `paved_tile_state`.
  The regional subscription had finished, but `RegionRoads` still waited for
  the missing callback. The 6.71 MiB staged vector became an 8.50 MiB hash
  table on a live edit. With no paving callback it could keep adding unmatched
  locations for the lifetime of the region. `AtlasRoads::ready` now releases
  staging, compacts any paving and switches to the existing 2,048-entry
  pending window. This happens after the SDK poll dispatches all core table
  callbacks (`websocket/mod.rs` and `websocket/startup.rs`). Doing it inside
  `on_applied` would drop real joins. Both callback orders, missing tables,
  interleaved edits and reconnects are covered by tests. A complete road
  snapshot already released staging before this change.
* **Passive crafts.** SQLx kept the SQL text and a `PgTypeInfo` per parameter
  for each distinct `VALUES`/`IN` length per connection. The default cache
  holds 100 statements per connection, with no corresponding byte limit.
  `shrink_buffers` addresses socket buffers and leaves this cache intact.
  Cold passive statement stacks grew from 0.52 MiB after one pass to 2.50
  after five; warm reached 2.55. The live worker now reuses the existing
  nine-array `unnest` upsert and `ANY(bigint[])` delete predicate. Those
  stacks held **0.012 / 0.015 MiB** at idle. Coalescing, delete chunking,
  null versus zero slots and notification ordering are unchanged.

### Single-region live heap, MiB

| Point | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Simultaneous high water | 117.75 | 109.15 | 123.87 | 118.77 |
| Startup, DB quiet | 33.14 | 26.11 | 34.14 | 27.45 |
| Pass 1 | 37.16 | 27.88 | 37.45 | 28.46 |
| Pass 3 | 38.95 | 28.42 | 39.20 | 29.04 |
| Pass 5 | 40.24 | 29.01 | 40.60 | 29.39 |
| 20 extra connections | 40.29 | 29.17 | 40.74 | 29.53 |
| 60 extra connections | 40.29 | 29.16 | 40.74 | 29.44 |
| 15 s idle | 40.15 | 28.95 | 40.61 | 29.32 |
| End of trace | 1.28 | 1.08 | 1.01 | 0.91 |

### Nine-region live heap, MiB

| Point | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Simultaneous high water | 133.72 | 131.44 | 139.47 | 146.13 |
| Startup, DB quiet | 33.84 | 27.29 | 35.26 | 28.42 |
| Pass 1 | 39.06 | 30.73 | 39.92 | 31.54 |
| Pass 3 | 40.68 | 32.70 | 42.07 | 32.13 |
| 15 s idle | 40.63 | 32.66 | 42.04 | 32.07 |
| End of trace | 1.59 | 1.82 | 2.10 | 2.13 |

The **warm peak rose 6.66 MiB**. It occurred 0.55 s into startup, while
6.71 MiB of road staging overlapped claim construction. The baseline peaked
at 0.41 s with almost no road staging on the stack. Both builds allocate
that vector before the driver can release it. This result gives no evidence
of a consistent peak reduction. The changed cold run also held a larger
craft activity buffer after the last burst.

### Where the remaining memory went

Approximate mutually exclusive allocation-stack groups after the changes.
Each trace is charged once; the allocating code can differ from the final
owner. Statement preparation and metrics take precedence over calling workers.
Catalog includes identifiable recipe, item-list, item and cargo stacks;
generic cache and database loading frames can land in the remainder.

| Idle allocation stacks | Cold MiB | Warm MiB |
|---|---:|---:|
| Catalog | 6.96 | 8.44 |
| Claim location index | 5.36 | 5.36 |
| SQLx statement preparation and cache | 5.79 | 2.86 |
| Player state, stats, equipment, activity | 2.60 | 2.48 |
| Rankings | 1.38 | 3.06 |
| Metrics and tracing | 0.74 | 0.62 |
| Other SQLx | 0.41 | 0.59 |
| Other caches, workers, SDK, runtime and ambiguous records | 5.71 | 5.92 |

**Startup peak:** the warm single-region high water included 30.19 MiB on
location worker stacks, 20.17 MiB decoding active buffs, and 9.00 MiB decoding
inventory. Location stacks fell to 0.05 MiB and the two decoder groups fell
to zero at idle. The warm nine-region baseline instead caught 26.72 MiB
of claim-index construction overlapping SDK decoding. One peak per run is
sensitive to worker scheduling. The next startup experiment should measure
how much optional buff decoding overlaps core snapshots, including the cost
to time-to-first-stats if delayed.

**Remaining growth:** from pass 1 to 5 the changed heap still gained
1.13 MiB cold and 0.93 MiB warm. Other SQLx statement stacks accounted for
about 0.86 and 0.81 MiB. Player upserts, traveler tasks, deployables and
local claims are candidates for the same fixed-shape treatment. Cold ORM
snapshot writes alone retained 3.17 MiB at idle versus 0.03 MiB warm.
Consider bypassing preparation caching selectively for one-off bulk writes;
disabling it across the pool would also affect hot reads. Another candidate
is `crafting/events.rs`: `batch.clear()` retains the largest burst allocation
(2,688,000 bytes in the changed cold nine-region run). Measure idle-only shrinking
against repeated bursts before adding allocation churn.

**Exit:** no sustained growth appeared across the three groups of identical
client operations. In the cold baseline, instrumented RSS rose from 315 to
336 MiB between client groups 1 and 3 while live bytes changed by only
−297 bytes. The changed warm run ended with 0.33 MiB on metrics stacks,
0.29 MiB tracing and 0.10 MiB of ambiguous records. Larger nine-region
residuals included Prometheus DDSketch stores. Process-global recorders,
runtime storage and deferred reclamation can outlive the last sample.
The major caches and SQLx statements disappeared at shutdown. These short
runs cannot exclude slow leaks or growth with new IDs, labels or reconnects
to the upstream.

## Independent checks

Separate optimized development builds with mimalloc, `MIMALLOC_ALLOW_THP=0`
and `MIMALLOC_PURGE_DELAY=0`; two series in opposite order (ABBA, BAAB).
Medians of four processes per cell, one region and five back-to-back
unpaced passes. This run starts traffic as soon as the region is ready;
it has no pauses between passes or extra clients. Some trials overlapped
other local work. RSS includes allocator pages, thread stacks and mapped
files; it is not directly comparable with the Heaptrack table.

| Measurement | Cold before → after | Warm before → after |
|---|---:|---:|
| Quiet RSS, MiB | 172.09 → 160.98 | 169.65 → 151.04 |
| Quiet anonymous RSS, MiB | 124.69 → 114.60 | 122.19 → 104.85 |
| High-water RSS, MiB | 330.98 → 256.65 | 225.93 → 191.75 |
| API CPU, seconds | 3.85 → 3.49 | 3.88 → 3.74 |
| Last DB statement, seconds from launch | 1.70 → 1.68 | 1.23 → 1.18 |
| HTTP p50 / p99, ms | 2.24 / 9.39 → 2.37 / 9.10 | 1.79 / 11.92 → 1.75 / 10.13 |

Peak RSS here includes concurrent traffic. Quiet RSS varied (e.g. cold
after 157–184 MiB); the HTTP timings also overlap. All 16 runs drained,
delivered both subscribed messages and matched the seven table/payload
checksums and recipe/player digests within each mode. The PostgreSQL
`passive_craft_rows` test compared the two writers on 12,019 inserts then
12,019 updates, including null, zero and nonzero slots. Both stored the
same typed rows and canonical database digests. The single writer timing
was 125 → 97 ms for inserts and 127 → 111 ms for updates.

## Reproduce

From `rust/api-server` on Linux, use the private region-14 fixture and
`XP_SUBSCRIBER` from the [service replay](service.md). The harness launches a
local disposable TimescaleDB and loopback upstream. No production config is
needed. Each capture requires a fresh directory. The system-allocator builds
were `0707863df00c` and `ddf80c44998a` (binary SHA-256 prefixes); the
development builds were `66d1c043f440` and `1b6d234da3ce`.

```sh
CARGO_TARGET_DIR=target/heaptrack CARGO_PROFILE_RELEASE_DEBUG=2 \
  cargo gc build --release --features system-allocator --locked --offline
umask 077
export ONLINE=1 REPLAY_CHECK_APP_STATE=1
exe=target/heaptrack/release/bitcraft-hub-api
out=$(mktemp -d target/heaptrack/retention-XXXXXX)
REPLAY_HEAPTRACK_DIR="$out/one" API_CPUS=16-23 DB_CPUS=24-31 \
  REPLAY_TMPFS=1 LIVE_PASSES=5 python api/benches/backend/service.py "$exe"
REPLAY_HEAPTRACK_DIR="$out/nine" API_CPUS=0-7 DB_CPUS=8-15 \
  REPLAY_PROFILE=throughput STARTUP_REGIONS=9 RESOURCE_ROWS=300000 \
  LIVE_PASSES=3 python api/benches/backend/service.py "$exe"
for raw in "$out"/*/*.raw; do
  trace=${raw%.raw}.zst
  /usr/lib/heaptrack/libexec/heaptrack_interpret < "$raw" | zstd -q > "$trace"
  heaptrack_print -f "$trace" -m0 -p0 -a0 -T0 --disable-builtin-suppressions
  python api/benches/backend/heap_points.py "$raw" "$trace"
done
```

Interpret **before replacing the executable**. This harness uses the Arch
preload path `/usr/lib/heaptrack/libheaptrack_preload.so` and Heaptrack 1.5
raw format 3. Only the server is preloaded, preserving its PID for `/proc`
and SIGTERM. Keep the traces and generated CSVs private: they include local
paths, process addresses and stack information. The two profiles ran
concurrently on disjoint logical CPUs. Each cell has one complete trace.

Each pass delivers 124,637 recorded transactions, including 37,649 XP
updates, two subscribed sockets and 60 small HTTP requests. Each pause
checks the expected database counts and waits for 2.3 s of DB inactivity.
All 32 pass samples had zero estimated backlog and zero send errors. The
three subsequent groups each open, subscribe and close 20 sockets and
read the same three catalog routes. The final idle sample precedes the
last metrics and AppState checks. All eight captures drained successfully
and matched the corresponding database, recipe and profile checks.
Only region 14 carries recorded non-resource traffic. The larger variant
adds synthetic resource health and atlas snapshots for 300,000 nodes per
region. Neither variant includes a global staff feed or a large population.

`heap_points.py` first finds the global high-water event, then replays
address lifetimes at that event, at each marked file offset and at EOF.
The offset reflects the last flushed data; the preceding trace clock can
lag wall time during quiet periods. Join `*.points.csv` to `*.sites.csv`
by decimal `trace` within one capture. `allocated_by` identifies the
first sample after allocation, including the peak. Sum `bytes` within
one `stage`; don't sum inclusive parent frames. `requested_bytes` is
cumulative traffic through the allocator. For example, the changed warm
single-region run requested 2.53 GiB across 11.33 million calls.

Peak, call count and end-of-trace totals agree with `heaptrack_print` at
its displayed precision. Some addresses are allocated again before a
matching free. Like `heaptrack_interpret`, the replay associates the next
free with the latest allocation. It flags the older allocation as
`ambiguous` and includes its bytes in totals (0.04–0.34 MiB at exit).
These records cannot establish a leak.
