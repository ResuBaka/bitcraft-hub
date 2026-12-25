# AppState memory and latency

The baseline is the [snapshot memory](service.md#snapshot-memory) build
`42b401e80b31`. All builds use the same startup concurrency, database
batches, worker queues and Docker allocator settings. Times are local,
from optimized development and test profiles. See the [focused measurements](app-state-focused.csv)
and [server runs](app-state.csv) for the individual samples.

Across both nine-region series (eight processes per build and phase),
median quiet API RSS fell from **150.4 to 144.6 MiB** on warm restarts
and from **162.9 to 156.7 MiB** on cold starts. Warm anonymous RSS fell
from 107.9 to 99.5 MiB. Pairing adjacent launches within each series,
quiet RSS fell in seven of eight pairs and anonymous RSS in all eight
pairs, for both cold and warm starts.

The individual operations below got faster.
End-to-end results were mixed: warm completion rose from 3.15 to 3.25 s
and warm HTTP p95 during startup rose from 5.45 to 6.38 ms. The two
series had different background workloads and disk timings, so the
separate results below are important for interpreting these medians.
In a [separate one-region check](#http-after-startup) after the database
settled, warm HTTP p95 stayed near 5 ms.

## What stays in memory

* `AppState` is a shared handle. A clone increments one reference count.
  The research map, pool, shutdown controls, metrics and cache
  handles stay in the shared object. The size of one handle excludes that
  object and all cache data.
* Recipe and item-list map entries hold immutable reference-counted rows.
  A response builds two maps of handles and can keep reading its versions
  during an update. This avoids copying thousands of nested vectors and
  strings during serialization. A changed row costs an allocation and an
  old version can stay live while a response is using it. Comparison still
  checks the full model, including nested fields.
* The deployable cache keeps only owner, region, description ID and name.
  Changing the owner or region reuses an unchanged name. Database writes
  still use the full row.
* Regional health and stamina share a player key;
  either can be missing independently. Character snapshots own fixed-length
  slices. Live callbacks borrow the new values and reuse the allocation
  unless the length changes. Equal groups of eight floats skip conversion.
  A differing group and the tail use the same per-value comparison as before:
  signed zeroes compare equal and non-finite values all map to `null`.
* A dense claim index uses two bytes per z-coordinate and four bytes per
  column boundary. With relative IDs, 16-bit claim slots and 32-bit positions,
  this costs 12 bytes per tile plus directories, dictionary and hints.
  A sparse x range keeps the four-byte packed coordinates whenever that is
  smaller or equal. Full-width IDs, claim slots and out-of-range coordinates
  retain their fallbacks. Coordinate lookups search one column. Two small
  tables help recover a tile by entity ID. The first records the column
  at every 64th coordinate-ordered row. The second, for relative IDs only,
  records the maximum ID per full block of 64 ID-ordered rows. This limits
  indirect relative ID comparisons to one block and narrows the search
  for the column, including gaps between columns.
* On rebuild, the current occupant lists for edited coordinates replace
  the corresponding sorted ranges, including deletions. The worker sorts
  only the edited coordinates and reconstructs the ID permutation. Relative
  IDs use an eight-byte temporary sort key containing offset and position.
  This doubles the permutation scratch width during that sort, then releases
  the extra space before constructing the coordinate and claim arrays.

### Payloads in the recorded snapshot

These are x86-64 payload sizes before live edits. The claim figures include
the dictionary, search hints and both block tables. The other rows count
occupied key/value pairs only, excluding hash table slack, control bytes,
allocator overhead and the separate string and float buffers.

| Retained data | Rows | Before (bytes) | After (bytes) |
|---|---:|---:|---:|
| Overworld claims | 430,629 tiles, 628 claims | 6,037,926 | 5,244,538 |
| Health and stamina | 1,407 players with both | 90,048 | 33,768 |
| Character IDs, revisions and slice handles | 1,407 players | 56,280 | 45,024 |
| Deployable IDs and cached values | 5,592 deployables | 402,624 | 223,680 |

The recorded region spans 6,874 columns. Its reverse lookup tables cost
40,370 bytes. The two vital records used 32 bytes each including their keys;
the shared entry needs 24. A deployable value shrank from 64 to 32 bytes.
The recorded character rows have 86 floats each.

The existing `profile_claim_index_retained_heap` test forces full-width
IDs and wide claim slots in one synthetic region of 3,291,000 tiles. Its
base dropped from 66,646,848 to 60,175,888 bytes (20.25 to 18.28 bytes
per tile). `profile_claim_index_initial_join` also checked both delivery
orders with up to 1.5 million unrelated locations.

For a **temporary** recipe response, the occupied key/value pairs in its
two maps drop from 2,190,208 to 167,344 bytes. This also avoids copying
nested buffers. The shared cache itself still owns the models and pays
for one pointer and two reference counts per row. These figures cannot
be added to the process RSS differences below.

## Focused benchmarks

Medians of four processes per build, alternating the order within pairs.
Equipment and XP use the median of six passes within each process. The
timed runs here ran separately from the server workloads.

| Measurement | Before | After | Change |
|---|---:|---:|---:|
| AppState handle (bytes) | 456 | 8 | −98.2% |
| Clone and drop (ns) | 541.6 | 9.6 | −98.2% |
| Identical character callback (ns) | 210.3 | 40.9 | −80.5% |
| One value changed (ns) | 227.5 | 83.3 | −63.4% |
| All values changed (ns) | 465.4 | 410.0 | −11.9% |
| Equipment handler (ns) | 2,838 | 2,260 | −20.4% |
| Synthetic claim base (bytes) | 5,127,098 | 4,438,240 | −13.4% |
| Build including input clone (ms) | 32.50 | 23.30 | −28.3% |
| Coordinate lookup (ns) | 53.58 | 26.49 | −50.6% |
| Move including ID lookup (ns) | 1,408 | 985 | −30.1% |
| Rebuild (ms) | 34.87 | 14.64 | −58.0% |
| Recorded XP claim lookup (ns) | 54.94 | 51.12 | −7.0% |
| Recorded location decode through index ready (ms) | 53.56 | 45.06 | −15.9% |

For each timing in the table, the slowest new run was faster than the
fastest baseline run. The equipment, claim and location digests and
character revisions matched in every process. `replay_xp_parity`
produced the same scores and 113,012 notifications with identical payload
digests. In seven fixed-order worker passes per build, all 37,649 XP
events including their claim attribution produced the same digest
(`b7e623ea527650bd`). The disposable PostgreSQL
replay wrote 442,811 location rows with the same checksum on both queues.

On the larger full-width synthetic input, a separate four-pair run on CPU
10 measured coordinate hits at 169 → 94 ns, misses outside the x range at
28 → 5 ns, edits at 3.25 → 2.97 µs and rebuilds at 444 → 291 ms. The edits
include ID lookup. Half of the 4,096 moves target coordinates outside
the compact range.

### Reproduction

Run from `rust/api-server` with `XP_WIRE` exported to the private capture
path. For the location test, export `LOCATION_FIXTURE` as in the
[location replay](../sdk-location-snapshot.md), leaving `LOCATION_TEST_URL`
unset. Run each saved API library test executable on the same cores. For
comparison with the old code, add `profile_app_state` and
`profile_regional_cache` to the baseline, passing `Some(black_box(&row).clone())`
to its owned character callback.

```sh
cargo test -p api --lib --locked --offline --no-run
# Set TEST_BINARY to the absolute path printed by cargo.
EQUIPMENT_WIRE="$XP_WIRE" LOCATION_MODE=compact taskset -c 6-9 "$TEST_BINARY" \
  --ignored --nocapture --test-threads=1 profile_regional_cache profile_app_state \
  equipment_cache_replay compare_xp_paths location_state::bitcraft::replay::run
"$TEST_BINARY" --ignored --nocapture --test-threads=1 replay_xp_parity replay_xp_worker
taskset -c 10 "$TEST_BINARY" --ignored --nocapture --test-threads=1 \
  profile_claim_index_edit_latency profile_claim_index_lookup_latency \
  profile_claim_index_rebuild_heaptrack
```

`profile_regional_cache` uses 365,667 synthetic tiles with relative IDs,
two million lookups at populated coordinates, 4,000 moves, a rebuild and
verification of every ID. The byte count covers retained array payloads,
dictionary and lookup hints before edits.

`profile_app_state` uses 500,000 clone/drop pairs with nine research
entries and 500,000 callbacks per pattern with a synthetic 96-value row.
The callbacks measure the cache path with no subscribed player. The
equipment benchmark calls the handler directly, without HTTP or encoding
in the timed interval. The XP replay includes the region and claim locks.
The location test's `ready_ms` covers decoding, the checksum and the
claim/location join.

### Additional verification

An additional local check extracted the two index implementations and the
planner's tile loop into a standalone Rust program (`opt-level=1`, CPU 10).
It joined the fixture by ID, checked every tile by ID and compared all 628
planner sets and 144 map views to ordinary hash maps. The views were 128
cells square, centered on every 3,001st tile in capture order. Median times
from four processes per build, excluding region locks:

| Recorded lookup | Before | After |
|---|---:|---:|
| One planner set | 239 µs | 193 µs |
| One map view | 124 µs | 118 µs |
| Entity ID, capture order | 47.9 ns | 46.7 ns |
| Entity ID, stride 19,037 | 145.6 ns | 116.9 ns |

These are diagnostic timings. The two block tables were added because
the first version searched all column boundaries on every ID hit. That
version took about 80 ns per ID in capture order.

Two additional local checks compared the optimized functions with simple
reference implementations:

* 500,000 mixed insertions, moves, claim changes and deletions, including
  wide coordinates and IDs. Checks before and after each forced rebuild
  covered 1,643,612 ID lookups and 200 map comparisons.
* 100,000 character updates with varied lengths, change density, signed
  zeroes, infinities and NaN payloads. Every delta matched a scalar comparison.

## Full server

Set `XP_WIRE` and `XP_SUBSCRIBER` as in the [service replay](service.md).
Run from `rust/api-server` with the two saved API executables:

```sh
ONLINE=1 REPLAY_DELAY_MS=60 STARTUP_REGIONS=9 RESOURCE_ROWS=300000 \
  REPLAY_PROFILE=throughput REPLAY_DOCKER_ALLOCATOR=1 REPLAY_CHECK_DESCRIPTIONS=1 \
  REPLAY_CHECK_APP_STATE=1 python api/benches/backend/service.py --series \
  "$OLD" "$NEW" "$NEW" "$OLD" "$NEW" "$OLD" "$OLD" "$NEW"

ONLINE=1 LIVE_RATE=25000 LIVE_PASSES=3 REPLAY_TMPFS=1 API_CPUS=16-23 DB_CPUS=24-31 \
  REPLAY_DOCKER_ALLOCATOR=1 REPLAY_CHECK_APP_STATE=1 \
  python api/benches/backend/service.py --series \
  "$NEW" "$OLD" "$OLD" "$NEW" "$OLD" "$NEW" "$NEW" "$OLD"

ONLINE=1 FRONTEND=1 REPLAY_TMPFS=1 API_CPUS=16-23 DB_CPUS=24-31 \
  REPLAY_DOCKER_ALLOCATOR=1 REPLAY_CHECK_APP_STATE=1 \
  python api/benches/backend/service.py --series "$OLD" "$NEW" "$NEW" "$OLD"

ONLINE=1 REPLAY_STEADY_HTTP=1 REPLAY_TMPFS=1 API_CPUS=0-7 DB_CPUS=8-15 \
  REPLAY_DOCKER_ALLOCATOR=1 REPLAY_CHECK_APP_STATE=1 \
  python api/benches/backend/service.py --series \
  "$NEW" "$OLD" "$OLD" "$NEW" "$OLD" "$NEW" "$NEW" "$OLD"
```

The nine-region test uses 300,000 synthetic resource nodes per region.
Only one region has recorded non-resource traffic. The server handles
124,637 recorded transactions per pass and two XP subscribers per phase.
The quiet RSS sample precedes the additional HTTP checks. These checks
cover all 7,921 recipes, 2,538 item lists, items and cargo, plus the
subscriber's health, stamina, maxima, character stats, equipment and
activity. JSON object keys are sorted before hashing.
The profile digest omits wall-clock server time and time-dependent buffs.
The recipe timing covers the HTTP read and excludes client JSON parsing.
The paced comparison replays one region three times, for 373,911
transactions per phase. It uses a separate disposable database on tmpfs.

The first nine-region series and paced run used `40174dc89783` and
overlapped on separate logical CPUs on the same host. Some phases also
overlapped compilation and tests. The remaining comparisons used
`51cdebcda5db`. The focused test executable was
built from that same source. The only code change was Clippy's recommendation
to iterate complete blocks with `as_chunks::<64>()` in place of
`chunks_exact(64)`. The partial block remains searchable.

The [service replay](service.md#snapshot-memory) describes the allocator
settings, measurement points and database checks. `ready_s` in the
results uses the last regional callback for the nine-region comparison
and the replay's readiness probe for the other comparisons. Cold starts
use migrated empty tables. Warm restarts use the data from that run's
cold phase. Each row of the CSV is one process. Times for committed XP
use the later of two clients. The event checksums exclude XP location
attribution: the independent movement and XP workers produce different
assignments even on repeated baseline runs. Total event counts were
checked; `xp_claim` and `xp_unknown` show cumulative counts separately.

### Nine regions with concurrent workloads

Medians of four launches per build and phase. All 15 checksums matched
by phase, including the six description tables. Each process received
37,649 XP callbacks. The post-replay recipe and profile digests matched.

| API measurement | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Peak RSS (MiB) | 250.5 | 246.7 | 216.5 | 198.8 |
| Quiet RSS (MiB) | 162.7 | 154.8 | 151.6 | 141.4 |
| Quiet anonymous RSS (MiB) | 120.0 | 112.2 | 109.0 | 99.1 |
| All regional callbacks (s) | 0.376 | 0.374 | 0.412 | 0.399 |
| First committed XP at both clients (s) | 1.170 | 1.160 | 0.853 | 0.548 |
| All XP callbacks received (s) | 0.655 | 0.707 | 0.674 | 0.671 |
| Last observed database work (s) | 11.277 | 9.779 | 3.199 | 3.104 |
| API CPU (s) | 1.725 | 1.690 | 1.650 | 1.700 |
| HTTP p95 (ms) | 6.98 | 6.64 | 6.35 | 7.54 |
| HTTP p99 (ms) | 8.43 | 8.91 | 8.39 | 11.36 |
| First full recipe JSON request (ms) | 39.53 | 38.88 | 39.73 | 40.55 |

The warm quiet RSS ranges were 145.6–155.0 MiB before and 140.1–142.2
MiB after. Database timing differed substantially: mean WAL sync time
ranged from 25 to 74 ms on warm baseline runs and 14 to 20 ms after.
That makes the faster committed XP and completion times hard to attribute.
Warm HTTP p95 and p99 rose; each phase had only 60 paginated or status
requests, so p99 is the slowest request.

### Nine regions in isolation

The same nine-region command ran on its own with the binary order reversed.
All 15 checksums and both HTTP digests matched the first series. Medians
of four launches per build and phase:

| API measurement | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Peak RSS (MiB) | 249.6 | 247.5 | 212.4 | 209.8 |
| Quiet RSS (MiB) | 163.8 | 158.2 | 148.8 | 147.6 |
| Quiet anonymous RSS (MiB) | 121.1 | 110.9 | 106.6 | 100.5 |
| All regional callbacks (s) | 0.365 | 0.364 | 0.386 | 0.392 |
| First committed XP at both clients (s) | 1.183 | 1.594 | 0.667 | 0.684 |
| All XP callbacks received (s) | 0.653 | 0.619 | 0.666 | 0.669 |
| Last observed database work (s) | 9.940 | 10.428 | 3.125 | 3.290 |
| API CPU (s) | 1.635 | 1.595 | 1.615 | 1.600 |
| HTTP p95 (ms) | 6.14 | 5.07 | 5.08 | 5.15 |
| HTTP p99 (ms) | 10.36 | 6.46 | 5.24 | 6.45 |
| First full recipe JSON request (ms) | 36.99 | 35.62 | 38.19 | 36.76 |

Warm HTTP p95 was within 0.07 ms. The slowest request rose by 1.21 ms,
with ranges of 5.06–13.21 and 5.61–11.71 ms. Warm completion took 165 ms
longer, and the first committed XP on cold starts arrived 412 ms later.
Both effects reversed direction from the concurrent run. The median of
the cold runs' mean WAL sync times rose from 57 to 69 ms. API CPU was
slightly lower in both phases. Warm quiet anonymous RSS ranges were
102.8–108.6 MiB before and 99.3–101.7 MiB after.

### Paced traffic

Medians of four processes per build and phase. All processes kept up
with 25,000 transactions/s, received 112,947 XP callbacks per phase and
drained cleanly. The six database checksums matched by phase, as did
the catalog and player profile digests.

| API measurement | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Peak RSS (MiB) | 185.9 | 184.3 | 169.1 | 162.3 |
| RSS after pass 3 (MiB) | 130.7 | 127.6 | 118.8 | 114.7 |
| Quiet RSS (MiB) | 131.2 | 128.2 | 119.5 | 115.2 |
| Quiet anonymous RSS (MiB) | 88.6 | 85.5 | 77.0 | 72.9 |
| First committed XP at both clients (s) | 0.952 | 0.937 | 0.726 | 0.779 |
| First committed XP after subscription (s) | 0.618 | 0.679 | 0.441 | 0.445 |
| Last observed database work (s) | 15.340 | 15.335 | 15.372 | 15.422 |
| API CPU (s) | 3.270 | 3.270 | 3.190 | 3.260 |
| HTTP p95 (ms) | 9.85 | 10.24 | 7.70 | 7.25 |
| HTTP p99 (ms) | 15.50 | 15.18 | 14.52 | 11.55 |
| First full recipe JSON request (ms) | 36.59 | 36.67 | 38.41 | 38.73 |

Warm quiet RSS ranges were 119.3–122.5 MiB before and 115.0–116.2 MiB
after. Warm completion took 50 ms longer and the API used 70 ms more CPU.
First committed XP arrived 53 ms later from launch and 4 ms later from
subscription. Cold subscription-to-XP rose 61 ms. Timings overlapped,
including on the first JSON read. This short run checks startup backlog
and memory while applying updates; it cannot measure long-term growth.

### Concurrent catalog requests

`FRONTEND=1` added 60 compressed MessagePack catalog requests alongside
the 60 ordinary HTTP requests. This smaller check used two launches per
build and phase on tmpfs. The six database checksums and both post-replay
digests matched. Catalog responses during startup vary with the progress
of initial synchronization (3.9–5.3 MB total cold, about 25.4 MB warm).

| API measurement | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Peak RSS (MiB) | 229.7 | 236.2 | 205.3 | 211.0 |
| Quiet RSS (MiB) | 160.3 | 158.6 | 157.5 | 156.5 |
| Quiet anonymous RSS (MiB) | 117.1 | 110.6 | 114.4 | 108.3 |
| Catalog p50 (ms) | 0.68 | 0.65 | 0.71 | 0.70 |
| Catalog p95 (ms) | 2.99 | 6.51 | 26.37 | 26.58 |

Both peak RSS medians rose by about 6 MiB, with overlapping ranges.
Cold catalog p95 varied from 1.58 to 11.43 ms on the new build. Sharing
rows reduces copying, but the HTTP results show no consistent latency win.

### HTTP after startup

`REPLAY_STEADY_HTTP=1` repeats the ordinary item, building and region
status requests after the database reaches quiet and the additional
catalog and player checks finish. Two clients made 600 requests each,
returning a combined 21,985,600 bytes in every phase. This one-region
comparison used tmpfs and four launches per build and phase. All six
database checksums and both HTTP digests matched.

| API measurement | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Peak RSS (MiB) | 218.2 | 224.2 | 174.9 | 180.8 |
| Quiet RSS (MiB) | 152.5 | 153.9 | 138.5 | 139.3 |
| Quiet anonymous RSS (MiB) | 110.0 | 106.0 | 96.1 | 91.7 |
| HTTP p95 (ms) | 7.80 | 6.22 | 9.12 | 7.42 |
| HTTP p99 (ms) | 10.73 | 10.30 | 12.90 | 10.55 |
| Steady HTTP p50 (ms) | 1.205 | 1.093 | 1.133 | 1.080 |
| Steady HTTP p95 (ms) | 5.064 | 4.923 | 4.998 | 4.989 |
| Steady HTTP p99 (ms) | 5.558 | 5.256 | 5.440 | 5.308 |

The steady median fell in every pair. Warm steady p95 differed by less
than 0.01 ms and the p99 ranges overlapped. These requests ran after
the memory samples. In this series, quiet anonymous memory fell by
4–4.4 MiB while total quiet RSS rose by 0.8–1.4 MiB and peak RSS rose
by about 6 MiB. Process RSS includes file-backed pages as well as heap
memory, so smaller cache structures need not reduce RSS in every run.
