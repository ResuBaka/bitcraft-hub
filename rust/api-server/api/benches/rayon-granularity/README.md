# Rayon granularity on four physical cores

**Keep live XP classification serial.** Consider Rayon for expensive work already
available together, especially the large claim-index sorts if startup/rebuild
latency matters. Parallel inventory encoding reduced elapsed time but consumed
more aggregate CPU. These are component results, not API or query latency.

| Work ready when called | Serial elapsed | 2 Rayon threads | 4 Rayon threads | 4 threads: paired process CPU change |
|---|---:|---:|---:|---:|
| Classify one 20-skill XP pair, parallelize within pair | 15 ns/update | 2,380 ns | 2,936 ns | much higher |
| Classify 32 ready pairs across updates | 16 ns/update | 95 ns | 104 ns | +2,461% |
| Classify all 37,649 ready pairs across updates | 15 ns/update | 7.8 ns | 4.1 ns | +4% |
| Serialize up to 4 inventory rows | 6.28 µs/batch | 6.90 µs | 6.00 µs | +286% |
| Serialize up to 16 inventory rows | 24.19 µs/batch | 16.70 µs | 11.72 µs | +94% |
| Serialize up to 32 inventory rows | 46.67 µs/batch | 30.83 µs | 17.70 µs | +52% |
| Serialize a real flush (196–254 rows) | 353 µs/flush | 191 µs | 105 µs | +13% |
| Claim-coordinate sort + ID permutation (365,667 synthetic tiles) | 16.82 ms | 10.36 ms | 5.71 ms | +21% |

* XP input: all 37,649 captured old/new pairs, 20 skills each. Control uses
  the worker's first-difference/suffix check. The intra-pair candidate uses
  one parallel fold/reduction to distinguish zero, one or multiple changes;
  results match control for every captured pair. Outer-parallel candidates
  run the serial classifier on independent inputs and write each result back
  to its original position. Neither the queue nor stateful worker side
  effects are parallelized or timed. The all-ready case is an offline upper
  bound: [delivery replay](../xp-compact-delivery/README.md) found one XP
  update per XP-bearing transaction. Do not wait for batches merely to use Rayon.
* Inventory input: 27 PostgreSQL flushes, 5,949 rows, 128,933 pockets.
  `serde_json::to_string` is unchanged; the candidate parallelizes across
  inventories and collects outputs in order, not across pockets. Every output
  string is compared with serial. Small batches are subdivisions of each real
  flush, not claims about the live flush size. Rayon minimum split length 1 for
  small subdivisions, 8 for full flushes and XP parallel iterators. At full
  flush size **two threads** reduced encoding wall time by 46% in all six pairs
  with 7% more CPU. Saving ~0.16 ms of preparation with two threads does not
  imply a comparable percentage improvement at PostgreSQL acknowledgment.
* Claim input: same synthetic ID/claim/coordinate generator as the compact-index
  benchmark, sized to roughly one region. Compare `sort_unstable_by_key` with
  `par_sort_unstable_by_key` for the coordinate-sorted narrow rows and ID-order
  permutation. Includes identical vector copies, ID extraction and destruction.
  Verify coordinate ordering and exact tile tuples in reconstructed ID order;
  equal-coordinate ties need not have identical physical order. Excludes wide
  rows, claim dictionary construction, locking and publication. Confirm the
  full index build under concurrent ingestion before changing production.
* Release opt-level 3, Rust 1.100.0, Rayon 1.12.0, mimalloc v3, Linux Ryzen 9
  9950X3D; `taskset -c 4-7` for the entire process. Six blocks cycle all
  orderings of serial/2/4. Each arm runs in a fresh process, constructs its
  shared pool once and warms the workload. Wall time uses `Instant`; Linux
  process CPU includes the caller and **all** Rayon workers. Columns are
  independent medians; percentage changes are median paired differences.
  No simultaneous Tokio, DB, or multi-region load in the benchmark. Keep
  CPU-bound jobs bounded; a synchronous Rayon call in a Tokio worker also
  blocks that worker until completion.

[Probe](probe.rs) · [raw samples](samples.jsonl). Reproduce on Linux using the
private region-14 wire file and the inventory writer's JSON fixture
(`steps[].rows[].pockets`; see [capture](../live-inventory-writes/capture.py)).
`$out` must not exist; use private paths for fixture data.

```sh
export XP_PAIRS=/private/xp-pairs.bin INVENTORY_JSON=/private/inventory.json
python3 xp_input.py "$WIRE" "$XP_PAIRS"
python3 measure.py "$out" > results.jsonl
```
