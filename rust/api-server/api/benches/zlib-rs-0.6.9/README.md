# zlib-rs 0.6.8 vs 0.6.9

**Keep the patch for its correctness fixes; no material receive-path speedup
on this x86-64 host.** The full SDK pass took 239.79 vs 242.51 ms of thread
CPU. Its +0.89% paired change was comparable to the +0.75% change on the
uncompressed negative control. Complete mixed-pass user instructions differed
by +0.01%. Isolated Rust inflate trended 0.7–1.0% faster, winning 7/10
pairs on each subset.

| Workload | 0.6.8 median | 0.6.9 median | Paired CPU change | 0.6.9 lower |
|---|---:|---:|---:|---:|
| SDK mixed, ms/1k frames | 1.924 | 1.946 | +0.89% | 2/10 |
| SDK gzip transactions, ms/1k | 6.343 | 6.351 | +0.20% | 4/10 |
| SDK uncompressed transactions (control), ms/1k | 0.543 | 0.549 | +0.75% | 3/10 |
| SDK snapshots, ms/snapshot | 8.426 | 8.337 | −0.82% | 7/10 |
| SDK gzip transactions, Rust forced, ms/1k | 7.286 | 7.248 | −0.18% | 6/10 |
| Isolated Rust inflate, gzip transactions, ms/1k | 5.533 | 5.506 | −0.67% | 7/10 |
| Isolated Rust inflate, ms/snapshot | 5.333 | 5.280 | −0.97% | 7/10 |
| Outbound synthetic JSON deflate, ms/1k | 0.1511 | 0.1519 | +0.83% | 3/10 |

Mixed single-frame and burst p99 paired changes were −1.76% and −0.30%;
neither establishes a live service latency gain. Both versions matched the
previous ordered transcript (124,644 frames and 384,303 callbacks) and
encoded the synthetic messages into the same 414,931 aggregate payload bytes.
[Raw samples](samples.jsonl) · [paired summary script](summary.py).

The region-14 capture contains 124,644 frames. Of its 20,521 gzip transactions
only 539 reach Rust in the default configuration: the same native guard
[accepted 19,982](../sdk-small-gzip-native/coverage.json) in the previous
replay. The six snapshots, in contrast, all go through Rust (8.14 MB of wire,
44.02 MB of plaintext). A separate control replays the 104,116 uncompressed
transactions; they never call either inflater.

## Method

* Both release builds use the API's flate2 1.1.11, SDK `33b669986`,
  libdeflater 1.26.1, mimalloc v3 and fat LTO. The build script checks that
  only `zlib-rs` differs between the replay locks. Linux x86-64, Ryzen 9
  9950X3D, rustc 1.100.0. Each pair runs in adjacent fresh processes pinned
  to CPU 5; which version runs first alternates.
* The [SDK callback replay](../sdk-small-gzip-native/README.md) uses exactly
  the same reconstructed region-14 wire bytes and capture-compatible bindings
  as before. `native` takes the normal native-small-gzip path with streaming
  fallback; `rust` forces all frames through the actual Rust streaming decoder.
  Each includes SDK envelope decoding, generated row parsing and callbacks.
  Transcript SHA-256 covers envelopes and ordered callbacks, outside timing.
  CPU is calling-thread time over four passes after warmup. Mixed p99s come
  from a separate wall-clock pass with bursts of 32 already-ready frames.
* `inflate` uses flate2's `bufread::GzDecoder` directly over each captured
  gzip member, reads through its trailer into a reusable plaintext vector and
  compares a length-framed plaintext digest across versions. CPU over six
  passes, excluding file access, hashes, BSATN decoding and callbacks.
* `deflate` uses sockudo-ws 3.1.1's actual permessage-deflate encoder with
  the API's compression level 1 and default window/context takeover, on
  20,000 pre-serialized, **synthetic** `TotalExperience` JSON notifications.
  One connection per pass; the warmup round-trips messages and the runner
  checks aggregate payload bytes across versions. CPU covers twelve encode
  passes; serialization, decoding and network I/O are outside timing.
* Raw CPU measurements are ms per 1,000 selected frames/messages. Retired
  user instructions and cycles are `perf stat` counts for the whole process,
  including setup/validation/warmup, **not** just the timed region. Deltas
  are medians of within-pair percentage changes.

The [upstream release notes](https://github.com/trifectatechfoundation/zlib-rs/releases/tag/v0.6.9)
describe primarily correctness fixes (including a drop-time undefined-behavior
fix), along with compression match-finding and architecture-specific work.
The [inflate dispatch inlining](https://github.com/trifectatechfoundation/zlib-rs/pull/586)
explicitly excludes x86-64, and the level-1 `deflate_quick` shortcut is for
AArch64. Neither optimization should be counted as a Ryzen speedup.

## Reproduce

Requires the private [region-14 capture](../sdk-decode/README.md), a local
SDK git checkout containing `33b669986`, Linux `taskset`/`perf`, and the
dependencies cached in Cargo (including both `zlib-rs` versions). `$out`
must not exist. Only aggregate samples are published.

```sh
python3 build.py "$out" "$SDK_REPO"
python3 measure.py "$out" "$WIRE" 5 10 > results.jsonl
python3 summary.py < results.jsonl
```
