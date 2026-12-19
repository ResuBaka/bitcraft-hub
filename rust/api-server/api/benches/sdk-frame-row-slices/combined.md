# Incremental test on top of native small gzip

**Do not integrate row slicing into the primary SDK.** On the complete
gzip-enabled replay, median paired CPU changed **+0.14%** (19/40 pairs
faster; descriptive 95% interval **−0.61% to +0.53%**). Allocations fell
**13.56%**, but this did not buy measurable callback-delivery CPU savings.
At depth 32, the candidate retired more instructions in every pair, and
neither CPU nor p99 favored it. Keep the rebased patch as a benchmark
artifact. The four production files in the primary checkout were left
unchanged.

[Raw samples](combined-samples.jsonl) · [test results and binary IDs](combined-checks.json)
· [summary script](combined-summary.py).

| Gzip enabled in both arms | Frames | CPU ms/pass, control → slices | Paired CPU | Faster pairs | Paired user instructions | Allocations/pass, control → slices |
|---|---:|---:|---:|---:|---:|---:|
| Full mix, immediate delivery | 124,644 | 266.818 → 265.638 | +0.14% | 19/40 | −1.11% | 3,356,738 → 2,901,459 |
| Full mix, depth 32 | 124,644 | 266.095 → 267.987 | +0.69% | 5/16 | +0.59% | 3,356,738 → 3,342,502 |
| All transactions, immediate | 124,637 | 202.479 → 204.129 | +0.77% | 7/16 | −1.86% | 3,184,893 → 2,729,614 |
| Plain transactions, immediate | 104,116 | 66.969 → 68.107 | +1.36% | 6/16 | −5.53% | 2,265,053 → 1,809,774 |
| Gzip transactions, immediate | 20,521 | 134.452 → 135.755 | +0.28% | 5/12 | +0.26% | 919,840 → 919,840 |

The first two CPU columns are independent medians; paired change compares
each candidate with its adjacent control. On the full mix the two run orders
gave **−0.10% and +0.21%**. Combining each AB/BA quartet instead gave
**−0.18%**, only 11/20 quartets lower. Full-mix paired user cycles were
**−0.03%**. These are consistent with flat CPU despite 455,279 avoided
allocations. The depth-32 guard cut the saving to 14,236 allocations (0.42%);
paired user cycles there rose 0.63%. The earlier gzip-off plain CPU saving
did not reproduce in this matched integration build. This comparison
does not identify a single cause for the difference.

For 32-frame bursts, median p99 from burst readiness to last callback entry
was **102.92 → 106.97 µs** (+5.55% paired; 4/12 lower). From each frame's
own decode start it was **70.51 → 73.37 µs** (+4.55%; 4/12 lower).
Both intervals crossed zero (burst −4.47% to +9.79%, frame −3.07% to
+5.62%): no established tail improvement or definitive tail regression.

The control is `33b669986d612fab53ee5069377c46c1bbef0681` with
`native-small-gzip` enabled. The other arm adds only [the rebased four-file
SDK/SATS diff](combined.patch). Both have one `SmallGzip` per native
connection. A miss (including all plain frames) falls back to regular
parsing in the control and the queue-guarded native parser in the candidate.
Large frames, backlogged envelopes and raw-row-retaining configurations
still copy. Both paths keep access to the original payload for capture.

## Matched replay

The headline includes **all 124,644 frames** in their original order: the
identity, six gzip snapshots, 104,116 plain and 20,521 gzip transactions.
It constructs a separate split/frozen `BytesMut` for each frame, runs the
connection decoder, sends the envelope over a real unbounded raw channel,
then executes normal typed decoding, `process_message`, PK matching and
callback delivery, including destruction. All 23 live tables have their
applicable listeners. All 49 snapshot tables have both borrowed and owned
listeners. The timed callbacks consume their arguments through `black_box`;
only the untimed parity run serializes callback data.

Each CPU sample is a fresh process on CPU 2, one warm-up then four passes,
measured by current-thread CPU time. `perf stat` user instructions and
cycles cover the entire process. Release opt-level 3, fat LTO, line
tables, mimalloc v3, rustc 1.100.0, Ryzen 9 9950X3D. CPU arms were built
sequentially at identical source paths; the independent allocation-counting
builds used a second private directory. Rust allocation calls include
reallocations. Neither timing nor allocation totals include file read or
callback registration. The gzip C decoder is already warm in both arms.

The primary comparison uses 40 adjacent alternating A/B pairs. Secondary
controls: 16 pairs with a real queue depth of 32 on the full stream, 16 each
for mixed transactions only and plain transactions only, and 12 gzip-only
pairs. Paired deltas are candidate/control − 1, with negative values
favoring slices. The summary also reports the median in each run order
and a descriptive 95% block-bootstrap interval for the paired median (one
AB and BA per block, 5,000 resamples). Allocation counts are deterministic
per capture. For promotion, look for a repeatable full-mix CPU saving in
both run orders alongside the allocation reduction and exact parity, with
no material burst regression. A plain-only win is insufficient; the old
gzip-off CPU percentages are not additive.

The `dump` pass also records actual decoder hits without incrementing
counters in the timed passes. A gzip hit requires `SmallGzip::try_decode`
to return `Some`. A plain alias requires a nonempty decoded row's address
to lie inside that frame's **still-live** input owner. Enabling a Cargo
feature or seeing the right compression tag alone would not establish
that either optimization actually ran.

Latency uses a separate 12-pair run: 32 frames are marked ready, then all
32 envelopes are enqueued before callback delivery. Per-frame wall time
ends at entry to its last callback. `burst_p99` starts at burst readiness;
`frame_to_callback_p99` starts when that frame begins decode and therefore
also includes time spent in the raw queue. Frames without callbacks do
not contribute. The serial replay deliberately isolates SDK work. It does
not measure live cross-core handoff, network latency, real queue occupancy
or service CPU.

## Correctness and retention modes

In both batch sizes, both arms produced **293,406,965 byte-identical transcript
bytes** for 124,644 envelopes and 384,352 callbacks, also matching the
pre-gzip golden digest `d20dd2e29071f258f8f439712d7e54cd217cf98111fa2e92a100037509ee36f6`.
All four runs took the native gzip fast path **19,982** times. With immediate
delivery the control had zero frame-backed plain transactions and the
candidate had **104,116**; at depth 32 the counts were **0 and 3,274**.
Thus backlogged arrivals really selected the copying fallback. Transcripts
included the identity, every row of the gzip snapshots, every old/new live
row, callback kinds and table names. Temporary raw files were compared with
`filecmp.cmp(..., shallow=False)` and deleted.

[Feature tests and socket checks](combined-checks.json) passed on the
rebased private worktree. With gzip enabled, the SDK library passed 43
tests with client caching, 41 cacheless, and 41 cacheless with retained row
bytes, plus all nine streaming integration tests for each feature set.
The gzip-off cacheless library, SATS library, and wasm32 browser/gzip
compile check also passed on the SDK's pinned Rust 1.93.0.

The [loopback](combined-loopback.py) opened two real native WebSocket
connections per configuration and compared callback order across the gzip-only
control and all three candidate row-retention modes. It sent plain and gzip
transactions, empty/populated snapshots, an oversize-output gzip reducer
reply, malformed plain BSATN, bad gzip CRC and truncation, unsubscribe and
disconnect. It checked capture lengths, compression tag, exact decompressed
content, order and end of file. Rejected frames did not become records.
The rebased patch preserves the [measured queue-retention guard](README.md#memory-with-a-stalled-typed-parser);
gzip's bounded connection-local decompressor is present in both arms.

## Reproduction

From this directory use two fresh private outputs, a private loopback
directory, the region-14 wire and the same `game_module` bindings as in
[the original report](README.md). Use the API lock for the driver and the
SDK lock for its workspace tests:

```sh
umask 077
python3 combined-build.py prepare "$cpu" "$SDK"
python3 combined-build.py base "$cpu"
python3 combined-build.py candidate "$cpu"
python3 combined-build.py prepare "$count" "$SDK"
python3 combined-build.py base-count "$count"
python3 combined-build.py candidate-count "$count"
python3 combined-measure.py "$cpu" "$count" "$WIRE" > "$cpu/samples.jsonl"
python3 combined-summary.py < "$cpu/samples.jsonl"
python3 combined-loopback.py "$SDK" "$loopback"
# In an SDK checkout with combined.patch applied:
bash "$BENCH_DIR/combined-tests.sh"
```
