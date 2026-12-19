# Native uncompressed transaction row-buffer slices

**Final recommendation: keep row slicing benchmark-only.** On top of
`33b669986`, with native small gzip enabled in both arms, full-mix CPU
was flat (**+0.14% paired; only 19/40 faster**) despite **13.56% fewer
allocations**. The full-mix burst control showed no latency benefit. All
ordered output and loopback checks passed. The primary SDK remains gzip-only.
See the [integration results and decision](combined.md) and [raw measurements](combined-samples.jsonl).

## Earlier standalone experiment (gzip feature off)

Against `f22bb3201`, the queue-guarded candidate
eliminated **455,279 allocation calls (20.10%)** on the uncompressed capture
and reduced median paired CPU through callbacks by **2.53%** (8/10 pairs
lower). The full mixed transaction replay was close to flat: **−0.70%**,
6/10 lower. These results support fewer allocations and a modest targeted
CPU saving, not a service-wide speedup. Do not drop the empty-queue or
row-retention guards: the WebSocket payload can be a view onto a much larger
receive allocation.

[Standalone benchmark patch](candidate.patch) · [raw paired samples and memory measurements](samples.jsonl)
· [full ordered parity](full-parity.json) · [test results](checks.json).
The diff applies to `f22bb32014d3377218375b6a033d3d74775027c9`. Replay
hooks and generated bindings are not part of it.

| Release replay | Frames | CPU ms/pass, base → candidate | Median paired CPU | Paired user instructions | Allocation calls/pass, base → candidate |
|---|---:|---:|---:|---:|---:|
| Plain, immediate delivery | 104,116 | 70.606 → 68.547 | −2.53% (8/10 lower) | −8.41% | 2,265,053 → 1,809,774 |
| Plain + gzip, immediate delivery | 124,637 | 243.966 → 241.828 | −0.70% (6/10) | −2.52% | 3,204,875 → 2,749,596 |
| Plain, 32-frame bursts | 104,116 | 67.633 → 66.007 | −1.48% (9/10) | −1.30% | 2,265,053 → 2,250,930 |
| Large fused frames, copy fallback | 4,841 | 71.326 → 71.636 | +0.43% (4/10) | −1.22% | 1,872,786 → 1,872,786 |

Paired change need not equal the ratio of independent CPU medians.
User instructions fell in all ten pairs of every workload. The large-frame
control delivered the same 245,643 callbacks across builds and showed no
clear CPU change. The ordinary BSATN byte-field dispatch is specialized in
both owned and copying readers, so not every instruction change is a removed
copy. On the plain immediate replay, the allocation reduction exactly matches
the 455,279 nonempty row buffers. Actual hit rate, inter-core handle transfer,
allocator choice and live queue occupancy will affect the return.

## What is measured

`tokio-websockets 0.13.3` receives frames via `BytesMut::split_to`, then freezes
the payload. The release driver models this by copying each fixture record into
a **fresh frame allocation** and splitting/freezing it. Nothing sent through
the decoder can keep the complete recording alive. Both builds pay for frame
construction, native envelope decode, `futures_channel::mpsc` raw enqueue and
dequeue, generated typed decode, `process_message`, apply/PK pairing, callback
delivery and destruction. They use identical generated bindings and the same
[18-table callback registrations](../sdk-live/main.rs). The plain stream
covers all 18; the mixed timing stream also has five gzip-only tables without
listeners in this harness. Full parity registers those separately.

The throughput measurement is a serial replay on CPU 2, without network,
scheduler handoff, DB writes or application callback work. Each sample is a
fresh release process with a warm-up and four measured passes. The timer
reads current-thread CPU; `perf stat` user cycles/instructions cover the
whole process. Ten adjacent pairs alternate A/B order for each workload.
Allocation calls include reallocations and are measured in separate release
executables. A batch of 32 enqueues 32 messages before delivering them. This
tests the guard's fallback in a sustained burst; it is not a measurement of
live queue occupancy. A separate large-frame control concatenates complete
query sets from the plain capture into transactions of at least 8 KiB. This
changes transaction boundaries but preserves every original row list; the A/B
callback streams for these new boundaries are compared independently.
Ryzen 9 9950X3D; rustc 1.100.0; opt-level 3, fat LTO,
line tables, mimalloc v3, cacheless, Rustls and streaming-decompression.

## Ownership and scope

* Only native v2 uncompressed `TransactionUpdate`, at most 4,096 wire bytes,
  with neither `client-cache` nor `retain-row-bytes`, and an empty raw queue.
  All 104,116 plain transactions in this recording are 90–1,022 bytes.
  A valid length or offset does not become a new eligibility requirement.
* Normal SATS parsing reads the row length and checks the complete span before
  returning a `Bytes::slice_ref`. Offsets, fixed-width hints, table names and
  typed rows use their existing decoders. There is no second protocol parser
  or unsafe conversion. The ordinary `BufReader` implementation copies with
  `Bytes::copy_from_slice` (`to_vec().into()` in the pinned bytes crate).
* Frame length does **not** bound its backing allocation. With one socket
  producer and one serial typed parser, an empty-queue guard allows at most
  one sliced envelope queued plus one in the parser. Further arrivals use
  detached row buffers. Generated cacheless updates drop the raw rows during
  typed decode, so a backlog after that stage cannot pin frames. An individual
  small native payload could still pin an arbitrarily larger receive slab for
  its time in those stages. Cached or retained raw rows never take the slice path.
* Snapshots, reducer responses and other variants, larger transactions, browser
  frames and compressed payloads use the existing envelope path. Capture
  still runs only after envelope decode succeeds, on the original full frame.
  Previously accepted trailing data, typed decode errors and malformed-offset
  range panics are not normalized into different errors.

### Memory with a stalled typed parser

Live bytes are the counting allocator's requested bytes above the empty
channel, after enqueuing and dropping the producer's input handles. This
includes the channel nodes and parsed envelopes; it excludes the resident
fixture and allocator free lists. It measures **retention, not RSS**. Each
frame has a separate allocation, including the intentionally sparse slab
controls. Every queue returned to **zero extra live bytes** after draining.

| Raw queue | Frames | Baseline bytes | Candidate bytes | Extra bytes |
|---|---:|---:|---:|---:|
| Captured transactions, tight backing | 16,384 | 12,738,970 | 12,739,066 | 96 |
| Same frames, at least 8 KiB backing each | 16,384 | 12,738,970 | 12,747,102 | 8,132 |
| Large fused transactions, tight backing | 1,024 | 15,093,211 | 15,093,211 | 0 |
| One-byte row, 4,096-byte frame | 4,096 | 1,019,904 | 1,024,039 | 4,135 |
| Same row/frame, 1 MiB backing each | 128 | 31,872 | 1,080,487 | 1,048,615 |
| One-byte row, 4,097-byte frame | 4,096 | 1,019,904 | 1,019,904 | 0 |
| One-byte row, 1 MiB frame | 128 | 31,872 | 31,872 | 0 |

The synthetic one-byte row is followed by ignored trailing data so the
frame can be enlarged without enlarging any decoded field. A tiny eligible
frame on a sparse slab can retain **one whole slab**, even with the guard;
the queue does not multiply that cost by 128 or 16,384.

## Integration with native small gzip

The [incremental comparison](combined.md) uses committed SDK `33b669986` with
`native-small-gzip` enabled in **both** arms. Its [rebased diff](combined.patch)
preserves the connection-lived decoder, checking for plain row slices in the
fallback. Use the combined results, not the sum of the individual savings,
to judge this version.

## Correctness checks

[Full replay](full-parity.json): **124,644 envelopes and 384,352 callbacks**.
The A/B streams have exactly the same 293,406,965 bytes (SHA-256
`d20dd2e29071f258f8f439712d7e54cd217cf98111fa2e92a100037509ee36f6`).
The untimed differential run records every reserialized envelope, including
the connection message and six snapshots; all 23 observed live tables have
applicable insert/delete/update/event listeners. All 49 snapshot tables have
both borrowed and owned listeners, with empty callback batches represented.
It records callback kind, table, lengths, and serialized rows in delivery order.

[Tests](checks.json): the SDK passed with default caching, no cache and retained
row bytes, with and without streaming as listed; SATS library tests and the
wasm32 browser build passed. The native loopback connected twice per cache
mode and verified ordered empty/populated snapshots, insert, reducer update,
unsubscribe and disconnect. It compared every synthetic capture record with
the frame sent, including its lengths, and confirmed a rejected truncated
transaction produced no capture record. SDK tests compare truncations at
every byte, corrupt fields/lengths, bad offsets, trailing data, and exact
buffer aliasing at and above the size threshold and with a nonempty queue.

## Reproduce

Use fresh private directories, the bindings from [sdk-borrowed-pair](../sdk-borrowed-pair/README.md)
(regional `mod.rs` SHA-256 `b68926f6f27e6dcfff16d67294b053af09eb1c3a05cde0303697c1b15cf80bc6`),
offline Cargo dependencies, Bun, perf and the private `region14.wire`
(`c5c7878915085400621d32396d72a8d93c37ca80e6e2fc13859a3613a3bb3997`).
Run from this directory:

```sh
umask 077
python3 build.py prepare "$out" "$SDK_REPO"
python3 build.py base "$out"
python3 build.py candidate "$out"
python3 measure.py "$out" "$WIRE" > "$out/samples.jsonl"
python3 summary.py < "$out/samples.jsonl"
python3 full.py "$SDK_REPO" "$full_out" "$WIRE"
python3 lifecycle.py "$out"
```

`measure.py` and `full.py` compare length-framed output files byte for byte,
report only aggregates and delete the temporary raw output. The files include
decoded private data; do not publish them. `lifecycle.py` uses synthetic data.

For SDK validation, apply the patch in a clean `f22bb3201` worktree and run:

```sh
cargo test --locked --offline -p spacetimedb-sats --lib
cargo test --locked --offline -p spacetimedb-sdk --lib
cargo test --locked --offline -p spacetimedb-sdk --lib --no-default-features
cargo test --locked --offline -p spacetimedb-sdk --lib --no-default-features --features retain-row-bytes
cargo test --locked --offline -p spacetimedb-sdk --lib --test streaming_decompression \
  --no-default-features --features streaming-decompression
cargo check --locked --offline -p spacetimedb-sdk --target wasm32-unknown-unknown \
  --no-default-features --features browser
```

The workspace config enables `--cfg tokio_unstable`; include it explicitly in
`RUSTFLAGS` if local target-specific rustflags override that configuration.
