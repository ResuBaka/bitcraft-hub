# Live API after the borrowed-pair SDK, inventory delivery, and crafting flush changes

Local debug API, PID 57331, build ID `ef39a2ebf5678045f326bf1a3fa1f9788fb1e524`.
The executable contains the `f22bb32/sdks/rust/src/client_cache.rs` source path.
The comparison build used SDK `842b520c2`. This is a comparison of separate
live traffic windows, not identical inputs or deployment benchmarks.

## Measurement method

Each window is 120 s; process CPU is the change in `/proc/PID/stat` user plus
system time. The two denominators are received upstream WebSocket messages and
worker queue receives. `/metrics` was scraped every 20 s. Profiles use
`perf record -e cycles:u -F 199 --call-graph dwarf,4096`, and matching
non-inlined call paths weighted by sample period. Inclusive percentages overlap.
The comparison window had 3,483 samples, ten connected databases and zero client
subscriptions. It used 12.20 CPU s for 293,145 incoming messages and 370,310
worker receives (41.62 and 32.95 CPU ms/1,000, respectively).

| 120-second window | Previous | Current 1 | Current 2 |
|---|---:|---:|---:|
| Messages / worker receives | 293,145 / 370,310 | 301,259 / 379,240 | 304,233 / 379,791 |
| Process CPU seconds | 12.20 | 13.01 | 12.34 |
| CPU ms/1,000 messages | 41.62 | 43.19 | 40.56 |
| CPU ms/1,000 worker receives | 32.95 | 34.31 | 32.49 |
| Bytes/message | 425.05 | 422.29 | 417.40 |
| Worker receives/message | 1.263 | 1.259 | 1.248 |
| Row-list construction / primary-key pairing, % sampled user cycles | 2.51 | 0.53 | 0.62 |
| Entire SDK apply including callbacks, % sampled user cycles | 16.24 | 14.46 | 14.41 |

Both new windows had ten connected databases, no subscribe-applied events,
zero WebSocket subscriptions, and no HTTP requests other than metrics scrapes.
The first still had substantial post-start RSS movement (912 → 772 MiB); the
second was steadier (743 → 739 MiB). Combined: **41.87 ms/1,000 messages**
(+0.6% vs previous), **33.40 ms/1,000 worker receives** (+1.4%). These
windows support a cheaper SDK apply path, not a measured service-wide win or
regression. Inventory callback stacks had only 1 and 2 samples respectively;
neither profile sampled standalone crafting-progress formatting. Controlled
replays remain the stronger evidence for those two changes.

Local captures: `/tmp/opencode/api-borrowed-pair.mik0t5u5/` (3,994 samples)
and `/tmp/opencode/api-borrowed-pair.dem2w2r8/` (3,027 samples). Each has
`summary.json`, counter scrapes, and the user-cycle recording.

## New release probes

* **Small gzip transactions.** CPU 5, 10 alternating paired passes. Using the
  region-14 wire fixture, select gzip transactions with compressed frame size
  at most 4,096 bytes, the SDK's existing small-message threshold. Compare
  `flate2 1.1.11` / `zlib-rs 0.6.8` with a connection-reused native
  `libdeflate` decompressor and the same 8 KiB scratch size. On insufficient
  space the candidate retries through the streaming control. Both produced
  byte-identical output on all 20,516 selected transactions, including 534 spills.
  Median CPU for one pass: **127.26 → 74.87 ms**; median paired difference
  **−41.3%**, 10/10 lower. The probe measures inflate only. It does not exercise
  garbage input, all SDK error paths, callback delivery, or snapshots. Gate any
  library/default change on those checks and a full replay including fallback.
* **XP category sums.** In the same region-14 fixture, all 37,649 paired XP
  updates changed one skill and rescanned a category, for 752,980 category
  lookups. The 20 observed skill IDs were in 1–22. A release microbenchmark on
  CPU 5 compared a `HashMap<i64, u8>` against a 64-slot `Option<u8>` category
  table with map fallback. Both computed identical ordered sums. Across 12
  alternating pairs the median standalone sum fell **111.45 → 13.74 ns/update**,
  12/12 lower. This excludes descriptor publication and the rest of the worker.
  An application test should atomically publish category changes with the
  existing description map and check missing, removed and out-of-range IDs.
* **Uncompressed row-list copies.** A separate 1,756-sample release SDK replay
  through callbacks on CPU 5 put **17.97%** of sampled cycles in
  `BsatnRowList` deserialization (inclusive). The 104,116 uncompressed transactions
  contained 455,279 nonempty row buffers totaling 29,679,030 bytes. The
  current SATS `Bytes` deserializer creates a `Vec<u8>` first. Test slicing
  row data from an owned WebSocket frame instead; measure retained frame memory,
  refcount overhead, ordered callback parity and CPU. Not all deserialization
  time is copying. This is a different step from matching decoded row pairs.

Same-wire results for the shipped changes: [borrowed SDK pairs](sdk-borrowed-pair/README.md),
[inventory delivery](inventory-new-row/README.md), [craft flushes](craft-notification-interest/README.md).
