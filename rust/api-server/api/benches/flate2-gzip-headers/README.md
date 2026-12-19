# flate2: gzip headers without per-byte reads

**Recommend the [fields-only patch](fields-only.patch) for upstream, not a
production fork for BitCraft.** Paired change in CPU to decode a whole
synthetic member with a 64-byte payload, compared with released 1.1.11:

| Length of each of the two metadata fields | Slice input | Buffered reader (256 B) |
|---|---:|---:|
| Neither present (control) | +2.1% | −0.2% |
| 24 bytes | −17.9% | −32.6% |
| 256 bytes | −37.7% | −54.3% |
| 4,096 bytes | −56.4% | −62.9% |

All six metadata-bearing cases won 10/10 pairs. For the 24-byte case, the
buffered median dropped from 336 to 227 ns/member. Percentages are medians
of paired changes; times are independent medians. A larger payload with the
same header would spend a smaller fraction of its time in header parsing.

On captured data, raw transaction inflate moved +0.50% (3/10 lower),
Rust-only gzip through callbacks −0.50% (6/10 lower), and the production mix
+1.47% (3/10 lower; 1.933 → 1.951 CPU ms/1k frames). **The changed routine
never runs on this fixture.** Both sides produced the identical ordered
transcript for 124,644 frames and 384,303 callbacks.
[Focused patch samples](fields-samples.jsonl).

## What changes

[Fields-only patch](fields-only.patch) for flate2 1.1.11 (`cd065291`). The same
parser is still present in upstream `main` at `94d6150`. No new dependencies,
unsafe code, input formats or public API.

* For **FNAME and FCOMMENT**, look for the terminator in `BufRead::fill_buf()`
  and copy the available portion at once. Inspect at most the remaining limit
  plus one byte and consume only through the terminator (or the first byte
  proving the field too long). Empty fields, arbitrary nonzero bytes and the
  crate's existing 65,535-byte per-field cap retain their original behavior.
  `Interrupted` retries and `WouldBlock` preserves partial progress.
* [RFC 1952 §2.3.1](https://www.rfc-editor.org/rfc/rfc1952#section-2.3.1):
  FEXTRA and FHCRC keep using the existing handlers; header CRC still includes
  both NUL terminators when present. The DEFLATE backend, member boundary,
  trailer CRC32 and ISIZE checks are untouched. This affects gzip, not raw
  WebSocket permessage-deflate.

An [initial candidate](candidate.patch) also skipped empty parser states when
all optional fields were absent. We dropped this shortcut: the no-field slice
microbenchmark moved +0.02% (5/10 lower), and mixed replay varied from −14.5%
to +18.1% by pair. [Initial combined-patch samples](samples.jsonl).

## Checks and measurement

The [regressions](header_stream.rs) run against stock and patched 1.1.11.
They cover all 32 legal flag combinations, split headers with a one-shot
`Interrupted` or `WouldBlock` at every interior header offset, fragmented
write-side decoding, field length boundaries and reader position, bad FHCRC,
bad CRC32/ISIZE, every truncation of a member, reserved flags, single-member
trailing data and concatenated members. With the regressions installed, the
patched crate's unit and integration suites passed with both zlib-rs 0.6.9
(114 tests) and the default miniz backend (99 tests).

The [microbenchmark](headers.rs) decodes the **entire** same 64-byte body and
validates the trailer on every iteration, creating a fresh decoder each time.
Vary the length of **each** of filename and comment; the zero case omits both.
Test a direct slice and a `BufReader` with 256 bytes of capacity, including
its construction. These are synthetic metadata workloads. The real region-14
fixture has 20,521 gzip transactions and six gzip snapshots, **all FLG=0**.
The [SDK harness](../zlib-rs-0.6.9/README.md) measures the production mix
and separately forces captured gzip transactions through Rust.

Both binaries use the same checkout path, dependencies, zlib-rs 0.6.9,
mimalloc v3, fat LTO and Rust 1.100.0. Ten adjacent A/B pairs in alternating
order, pinned to the same physical CPU (logical CPU 5, Ryzen 9 9950X3D).
All timed CPU is calling-thread CPU after warmup, excluding file I/O.

## Reproduce

Start with the [previous replay's built `$out`](../zlib-rs-0.6.9/README.md),
a full flate2 git checkout, and the same private region-14 wire fixture:

```sh
python3 build.py "$out" "$FLATE2_REPO"
python3 measure.py "$out" "$WIRE" 5 > fields-samples.jsonl
python3 summary.py < fields-samples.jsonl
cp header_stream.rs "$out/flate2-headers/tests/"
cargo test --manifest-path "$out/flate2-headers/Cargo.toml" --features zlib-rs --lib --tests
cargo test --manifest-path "$out/flate2-headers/Cargo.toml" --lib --tests
```
