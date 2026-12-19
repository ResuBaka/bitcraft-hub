# Player equipment cache replay

Run from `rust/api-server` with an SDK frame capture containing the four
tables used in [replay.rs](replay.rs). Keep the capture private.

```sh
EQUIPMENT_WIRE=/path/to/region.capture \
cargo test --locked --offline -p api --lib \
  --features tokio-worker-queues,spacetimedb-tokio-websockets-rustls \
  player_state::equipment::replay::equipment_cache_replay -- --exact --ignored --nocapture
```

## Region 14, 2026-12-13

The capture supplied 1,407 equipped profiles, 14,054 equipped items and
2,238 equipment descriptions. All variants returned 32,402 bonuses and
the same combined JSON/MessagePack digest (`37052a4bec9f375d`). This
fixture has no presets. Preset ordering and ownership are tested separately.

Each cell is the median of eight process medians, rotating and reversing
variant order. Each process discarded one warm-up pass and measured five.
The workspace test profile uses opt-level 1 for the API, 3 for dependencies.
Times exclude frame decoding, SQL, response serialization and network I/O.

| Cache variant | Stats reload (µs) | Player lookup (ns) | Resolve slots (µs) | Handler (µs) | One writer (ns) | Four writers (ns) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Two DashMaps | 142.56 | 44.14 | 3.926 | 4.629 | 102.09 | 102.75 |
| Regional locks, original stats | 142.96 | 52.45 | 3.969 | 4.661 | 88.90 | 90.12 |
| Regional locks, raw stats snapshot | 167.16 | 52.42 | 3.695 | 4.383 | 88.14 | 90.44 |
| Regional locks, prepared stats snapshot, foldhash region index | 545.30 | 48.08 | 2.103 | 2.835 | 87.41 | 90.43 |

Each pass averages 50 complete stats loads, 200,000 player snapshots
(including copying the slots), and 8,000 calls each to slot resolution
and the equipment handler. The write scenarios replay the captured rows
as 200,000 upserts per thread, with one thread per region and the same
data replicated across regions. Four-writer time is the slowest thread's
elapsed time per upsert. These are synthetic writes, not live event rates.

- Capturing a region handle in the callbacks helps updates. The final
  implementation costs about 4 ns more per standalone lookup.
- Raw snapshots alone don't explain the handler improvement. Preparing
  finite bonuses and stat names once and sharing the resulting arrays
  saved about 1.8 µs per handler call for an extra 0.40 ms per full reload.
  The paired median handler reduction was 38.8%, faster in all eight blocks.
- A separate six-block control kept the regional DashMap and changed only
  stats to prepared snapshots. Median handler times were 4.606 µs baseline,
  2.854 µs stats-only and 2.836 µs combined. The stats-only variant took
  111/114 ns per write (one/four writers), versus 100/104 ns baseline and
  89/91 ns combined. The write improvement depends on the regional change.
