# Exact live ranks at one million players

The configured XP buckets feed distribution charts. Changing their width
changes the small histogram and its precision. Rank ordering lives in two
different arrays: one player per position and one position per registry slot.
The order remains descending by `(score, real player ID)`, including ties,
zeroes and negative values. A board can omit any registered player.

## What changed

* Split the sorted player array into circular blocks of 512, with one `u16`
  head offset per block. The reverse array stores a physical slot plus one;
  zero denotes absence. Subtract the block head modulo 512 to recover the
  logical position. An entire crossed block needs one player replacement,
  one reverse entry and a head rotation. Only the two partial ends may need
  per-player moves. The final short block stays contiguous.
* For a move of distance `d` the repositioning work is bounded by
  `O(min(d + 1, 512 + d / 512))` plus a directional binary search when
  the adjacent player changes order. The raw rank lookup stays constant time.
  Staff filtering adds a scan of registered staff slots. Resolve those slots
  when the roster or registry changes, including staff registered after the
  initial snapshot. Deep pages skip directly to their raw offset and compensate
  for staff above it.
* Use individual moves up to `clamp(players / 1024, 128, 1024)` changes. For
  larger batches up to 1/64 of the board, first apply updates that stay in
  place, checking against the current neighbor on each change. Decide again
  using the remaining count. A large batch flattens rotated blocks, compacts
  survivors, sorts changes and merges backwards in place. The incoming list
  can still grow to board size during initial population.
* Both immediate and published scores start at `i32` on the ranking system's
  boards and promote independently to `i64` on overflow. Promotion copies
  the column once and preserves its capacity hint. A single outlier can keep
  a whole column wide. The largest vectors grow by 1/8 when full to limit
  the memory cost of outgrowing the initial population estimate.
* Apply the pending operation's original score when updating counts. Only
  insertions and removals touch presence bits. The pending map uses the
  project's existing `foldhash` for internally assigned `u32` slots. The
  public ID registry retains its original hasher.
* Share equal top-100 rows across the last 16 revisions, including rows that
  have moved. If the order is unchanged, compare by position and copy only
  changed rows. With at least two unchanged rows the delta is always smaller
  in JSON and named MessagePack; avoid constructing and encoding a reset in
  that case. Close calls and reorders still compare both actual encodings.
  No client protocol, history depth or refresh interval changed.

## Memory

Measured retained vector capacity for one fully populated skill board with
an exact startup hint and scores inside `i32`:

| Players | Previous bytes | Current bytes |
|---:|---:|---:|
| 48,506 | 986,344 | 792,510 |
| 1,000,000 | 20,254,096 | 16,258,004 |

At one million players the removed merge vector saved 4,000,000 bytes;
1,954 block offsets cost 3,908 bytes. Both builds retain 4,096 bytes of
changed-player workspace. Aggregate boards previously needed 28,254,096
bytes each. They now need 16,258,004 bytes if both columns stay compact,
plus 4,000,000 bytes per promoted column. For **20 skills and seven
aggregates**, each fully populated with one million players, this projects
to **419–472 MiB from 575 MiB**, depending on aggregate widths and assuming
skills fit `i32`. This calculation excludes the shared registry, maps,
transient allocations, allocator overhead and client state. It is not RSS.

The reconnect test changes one score and swaps two rows on every revision.
It retains 115 distinct row allocations across 1,600 references. With heavy
churn that benefit diminishes; each unique row now has an `Arc` header and
allocation, and every revision has an array of pointers.

## Timing results

Medians across six processes per build. Publication times are per batch,
including ingestion. The one-million-player board is synthetic.

| Operation | 48,506 before | 48,506 after | 1 million before | 1 million after |
|---|---:|---:|---:|---:|
| Initial population, ms | 11.23 | 11.20 | 418.0 | 336.6 |
| Rank lookup, ns | 60 | 46 | 147.5 | 121 |
| 100-row page, ns | 872.5 | 461 | 1,687 | 1,226 |
| One stationary update, ns | 120.5 | 117.5 | 211 | 188.5 |
| 128 stationary updates, µs | 12.06 | 10.54 | 31.30 | 30.12 |
| 256 stationary updates, µs | 237.44 | 21.25 | 5,900.66 | 67.79 |
| 128 short moves, µs | 29.04 | 17.65 | 110.42 | 46.50 |
| One large jump, µs | 13.40 | 0.77 | 411.35 | 3.97 |
| 64 large jumps, µs | 940.02 | 79.10 | 26,416.30 | 385.69 |
| 256 large jumps, µs | 203.28 | 189.26 | 4,437.15 | 1,043.24 |
| 5,000 large jumps, ms | 1.13 | 0.99 | 6.35 | 5.66 |

The previous implementation switched to a full merge above 128 changes.
Increasing the limit unconditionally to 256 on the smaller board slowed
256 large jumps from about 205 to 303 µs in a preliminary run. Checking for
stationary updates separately kept the fast merge for that case.

| XP or top-100 operation | Before | After |
|---|---:|---:|
| Subscribed XP handler, ns/update | 855.5 | 804.5 |
| Unsubscribed worker CPU, ns/update | 442.2 | 423.4 |
| Publish one changed row, µs | 44.22 | 8.98 |
| Resume ten revisions behind, µs | 40.46 | 1.21 |

All subscribed passes matched on scores (`947a974b0863ea79`), 113,012
notifications and serialized payload digest (`6d5c24a6925b78e7`).
The fixed-order worker history including claim attribution matched
`b7e623ea527650bd` in all 84 timed passes. These are server-side timings;
the tests do not measure end-to-end XP latency at a player's device.

## Design background

* Bille et al., [Fast Dynamic Arrays](https://arxiv.org/abs/1711.00275):
  tiered vectors motivated the circular blocks. This implementation uses a
  fixed block size and an inverse index; its worst case still grows linearly
  with the number of blocks. An isolated sweep of 128, 256, 512, 1,024 and
  2,048 slots favored 512 for half-board moves at one million players;
  smaller blocks helped shorter moves on the 48,506-player board.
  A separate standalone correctness check populated `RankOrder` with
  two million players, applied 50,000 random moves, checked every forward
  and inverse entry, then reversed those moves and checked the original
  permutation. It exercised the ordering structure alone.
* [Sorted Containers](https://grantjenks.com/docs/sortedcontainers/implementation.html)
  uses variable-size sorted lists with a positional tree. [Boost ranked
  indices](https://www.boost.org/doc/libs/latest/libs/multi_index/doc/tutorial/indices.html#rnk_indices)
  use subtree sizes. Both are candidates for frequent large moves, with
  extra metadata or traversal for rank queries. Fixed-size blocks let this
  workload retain direct lookup and contiguous bulk merges.
* [Lucene GrowableWriter](https://lucene.apache.org/core/9_12_1/core/org/apache/lucene/util/packed/GrowableWriter.html)
  illustrates on-demand widening. Here the natural widths are signed 32
  and 64 bits. Delta encoding adjacent player IDs is unattractive because
  score order need not correlate with registration order. A packed 20-bit
  slot would fit one million positions, but requires repacking when the
  board grows and read-modify-write operations during moves. This option
  remains unbenchmarked. For very sparse skills, measure active/slot ratios
  before considering paged columns: scattered active IDs can touch every page.

## Full server cross-check

The [loopback replay](backend/service.md) ran two pairs in ABBA order with
disposable TimescaleDB, one recorded region, 124,637 transactions per pass
paced at 25,000/s, and cold then warm databases. Both WebSocket clients
received a postcommit history notification in all eight processes. Every
run drained all 161,274 queued messages without errors or pending ranks.
XP and history row counts and checksums, recipe and profile digests matched.
The history checksum here excludes location, which depends on worker timing.
This regional replay lacks a global staff feed, so it checks ingestion,
persistence and history delivery. Visible ranks and reconnects are covered
separately by the library tests.

| Quiet sample, mean of two runs per build | Cold before | Cold after | Warm before | Warm after |
|---|---:|---:|---:|---:|
| Leaderboard vector bytes | 947,852 | 793,648 | 895,004 | 675,350 |
| Active / allocated logical slots | 10,191 / 35,225 | same | 35,225 / 35,225 | same |
| Anonymous RSS, MiB | 82.93 | 81.51 | 72.38 | 69.69 |
| Total RSS, MiB | 125.22 | 128.24 | 114.65 | 116.16 |
| Peak RSS, MiB | 181.21 | 186.38 | 167.33 | 173.96 |

The leaderboard buffers shrank 16.3% cold and 24.5% warm, around 0.2 MiB
on this small fixture. The increase in non-anonymous resident pages exceeded
the drop in anonymous RSS. Two runs
per build cannot establish a process-wide memory improvement or explain
peak RSS variation. The million-player workload below isolates one board.

Server SHA-256: `51cdebcda5db80035bebc2c82168ca22ac07747df15d912e62c55ec31261a07d`
before and `66d1c043f44025750040fa237754dfb6beca9cfc038255d7ee1b4630f10c20ce`
after.

```sh
# rust/api-server; set XP_WIRE and XP_SUBSCRIBER as in backend/service.md.
cargo gc build --locked --offline -p bitcraft-hub-api
# Save each build's target/debug/bitcraft-hub-api as OLD and NEW.
ONLINE=1 LIVE_RATE=25000 REPLAY_TMPFS=1 API_CPUS=16-23 DB_CPUS=24-31 \
  REPLAY_DOCKER_ALLOCATOR=1 REPLAY_CHECK_APP_STATE=1 \
  python api/benches/backend/service.py --series "$OLD" "$NEW" "$NEW" "$OLD"
```

## Focused replay method

The [samples](leaderboard-live.csv) are six alternating-order pairs of
fresh processes on CPU 10. Run from `rust/api-server` with `XP_WIRE`
pointing to the private region-14 fixture. For the baseline, copy the two
ignored profile tests and replay timer into the pre-change workspace and
use its `ScoreWidth::Skill` for `ScoreWidth::Compact`. Save the printed
library test executable from each build:

```sh
cargo gc test --locked --offline -p api --lib --no-run
taskset -c 10 "$TEST_BINARY" --ignored --nocapture --test-threads=1 \
  profile_rank_publication profile_live_frames replay_xp_parity replay_xp_worker
```

* `profile_rank_publication`: one board, no staff, unique scores 32 apart,
  registration order permuted relative to rank. Measure 500,000 strided
  lookups and 10,000 pages at different offsets. Each update sample includes
  ingestion and synchronous publication, alternating a gain and its reversal.
  `local` gains one XP, `near` gains 160, and `jump` and `bulk` gain the
  board's entire score span. The suffix gives players per batch. Check the
  entire restored order, scores and page ranks after each case, outside timing.
  These tests use an owned pending map per flush. The service recycles maps.
* `profile_live_frames`: 5,000 top-100 publishes with one score changed per
  revision (including cloning the input) and 5,000 reconnects ten revisions
  behind. Measures frame selection and construction, excluding the database,
  final socket encoding, network and client rendering.
* `replay_xp_parity`: mean wall time per subscribed handler call, including
  enqueueing events, using a per-call clock. The publisher stops after initial
  ranks to make exact notification comparison deterministic. `replay_xp_worker`
  uses median thread CPU per update over seven passes with no subscribers and
  an independent publisher. All passes check 37,649 history rows by digest.
  The fixture has 233 updating players. Neither test represents one million
  simultaneously connected clients.
* Timings use the repository's optimized test profile. The 100 ms publisher
  interval and two-second selected-board poll still set the freshness of
  visible ranks. Per-event XP notifications continue to carry the most
  recently published rank.
