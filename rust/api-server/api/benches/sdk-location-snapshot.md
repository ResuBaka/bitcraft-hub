# SDK location snapshot handoff — controlled replay, 2026-11-22

**SDK decision: test the existing compact-row commit `f166a632` first;
do not enable per-query segmentation for all tables.** The
[compiled SDK comparison](#direct-sdk-speed-comparison) below found that the
blanket segmentation draft made captured live transactions 18% slower. The
128 KiB experiment is a separate, **location-initial-only** candidate to
measure incrementally on top of compact rows.

In the controlled application handoff replay, the 128 KiB prototype cut peak
heap on a saved region-14 subscription by **29.73 MB
(40%)** and reached claim readiness about **6 ms earlier**. Keeping the
original per-query vectors was faster to decode but saved only **6.27 MB**
at process peak. Neither change sped up PostgreSQL appreciably.

These are measurements of a location-only replay, **not** a whole-server
memory saving. The original 160.6 MiB figure was for simultaneous SDK
allocations in a different, nine-region run.

## What was compared

The control uses SDK `cbd072a`, `parse_row_list_as_inserts<LocationState>` and
`TableUpdate::append` in the same order as the generated regional `DbUpdate`.
It holds the SDK's `(&[u8], &Row)` insert-event vector during borrowed
dispatch (`into_event_diff` constructs the same entries for an insert-only
batch), drops the diff, then collects owned rows as the pinned SDK does.
This is a direct call-site replay, not a running `DbConnection`.

* **Per-query:** same SDK parser, `WithBsatn` rows and event references.
  Keep the three table updates separate through the borrowed consumer, then
  transfer their owned vectors in one writer envelope instead of merging.
* **Compact:** specialize **only cacheless initial `location_state`**. Check
  BSATN list boundaries for the five fixed-width fields (28 wire bytes),
  decode using the generated `LocationState` deserializer into at most 4,096
  plain rows per vector (32 bytes/row). No per-row `Bytes` or insert-event
  reference vector. The claim index borrows the ordered rows once and the
  writer takes ownership of the same segments. The 110 vectors together
  hold **14.24 MB**; 128 KiB is a **per-vector** cap, not backpressure across
  regions. The three arms all finish decoding before publishing anything.

The candidate runs in the [offline replay](location-snapshot/replay.rs).
The broad scratch change to SDK `TableUpdate` is not required to run it,
and the production subscription has not switched to segmented callbacks.
The replay calls the real claim index, LocationState batch coalescer, bounded
DB queue and `location_upsert_statement`. All arms used the **same pre-layout
index** from `9d89101e`; the isolated build included the working-tree
inventory writer. There were no live subscriptions or other tables being
written.

## Matched input and measurements

The first matching saved `SubscribeApplied` contained 430,629 claim tiles and
three location lists of **12,182 + 2,105 + 430,629 = 444,916 rows**. All 2,105
IDs in the second list also occurred in the first. Extraction kept table/row
order; no deduplication or sorting before delivery. The location and claim
fixture was identical for every run (SHA-256
`6f6017159304bb249dd071ac233e6eaf6a79025749a89fec0314382be0c8c4bb`).

| Location path | Decode | Claim ready | Writer handoff | Drain, SQL built | Drain, SQL executed | Peak live heap |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pinned SDK merge | 5.33 ms | 72.52 ms | 73.68 ms | 98.85 ms | 3.794 s | 73.49 MB |
| Per-query wrapped | **2.36 ms** | 69.97 ms | 71.53 ms | 99.07 ms | 3.835 s | 67.22 MB |
| Compact, 128 KiB segments | 3.27 ms | **66.64 ms** | **66.64 ms** | **94.48 ms** | 3.824 s | **43.76 MB** |

* Phase times are cumulative from location decode start. Claim rows have
  already been staged; ready includes a full ordered validation checksum,
  claim join and index build. Handoff includes any owned-vector conversion.
  Drain also includes a second validation checksum in the writer. Neither
  checksum is needed in production.
* Native optimized test process, SDK cache off, two Tokio workers, same
  binary, fresh process per run, rotating order. Medians of nine runs
  executing through SQL construction; median of three with SQL execution.
  Ready min–max: merged **66.4–75.2 ms**, compact **55.5–71.8 ms**.
  PostgreSQL drain min–max: **3.779–3.883 s** vs **3.811–3.837 s**.
  Don't treat the 30 ms difference in DB medians as a throughput change.
* Heaptrack process peaks are decimal MB, one separate run per mode with
  SQL built but not executed. They include fixture loading, claim staging,
  index construction and writer activity. In this fixture the SDK merge
  site alone reached **28.47 MB**. Removing it does not lower process peak
  by that amount: with per-query vectors, the row wrappers and **10.68 MB**
  of insert-event references still overlap the index build.
* Backlog: all **444,916 input rows** were still waiting for the writer at
  handoff in every arm. The largest **owned** vector capacity was 889,832,
  861,258 and 4,096 row slots respectively (Rust can reuse a wider wrapped-row
  allocation when collecting the narrower row). Every SQL run delivered
  **149 operations / 444,861 upsert rows**. Each mode observed **7 operations
  waiting immediately after a receive** in the 8-slot DB queue. Segment
  boundaries did not change flush boundaries. Earlier claim readiness does
  not imply earlier DB drain.

## Correctness checks

Both consumers saw ordered checksum `e65043000bc985a3` in all runs.
PostgreSQL runs used a fresh session-private table per process in a dedicated
scratch database. Every run kept an unrelated sentinel and produced **442,811
distinct captured IDs**. The aggregate hash over all six stored columns
(including the sentinel) was `3725457117017071165746`, also reproduced by an
independent last-row-per-ID pass over the wire data loaded via `COPY`.

`CompleteSnapshot` is the explicit completion envelope. An absent table
produces no envelope; a present empty table produces one empty envelope. A
malformed later list, including after a full 128 KiB segment, fails before
either consumer can publish. The reconnect test invalidates the region,
checks `Unknown` and no writer operation, resets, applies overlapping IDs,
then verifies the later live update wins. The location tests passed (11
non-ignored); this exercises consumer/reset semantics, not transport failure
on a live socket.

## Reproduce the offline run

From `rust/api-server` on a private copy of the input and source. For the
pre-index comparison use `api/src/claims/claim_location.rs` from `9d89101e`
**in the copy**. Use a distinct target/artifact directory. Fixture extraction
requires a fresh output filename; no credentials or raw rows belong in this
report.

```sh
umask 077
export CARGO_TARGET_DIR="$out/build" CARGO_PROFILE_TEST_OPT_LEVEL=2
export CARGO_PROFILE_TEST_DEBUG=line-tables-only CARGO_INCREMENTAL=0
features=tokio-worker-queues,spacetimedb-tokio-websockets-rustls
cargo test --locked -p api --lib --features "$features" location_state::bitcraft::
export LOCATION_CAPTURE=/private/region-14.capture LOCATION_FIXTURE="$out/region14.query"
# bin = api test executable printed by Cargo
prefix=location_state::bitcraft::replay
"$bin" --ignored --exact "$prefix::extract_fixture" --nocapture
for mode in merged per-query compact; do
  LOCATION_MODE=$mode "$bin" --ignored --exact "$prefix::run" --nocapture
done
# Repeat rotating order; set LOCATION_TEST_URL only to a private scratch DB
# for the SQL-executed runs. Unset it for the replay heap comparison.
LOCATION_MODE=compact heaptrack --record-only -o "$out/compact" \
  "$bin" --ignored --exact "$prefix::run" --nocapture
heaptrack_print -f "$out/compact.zst" -m0 -n5
```

Local evidence: `rust/api-server/target/location-replay-EnFglY/` contains
`samples.json`, the three traces and prints, `semantics.log` and
`independent-db-check.txt`.

**Live validation is deferred until the claim-index work is complete.** At
that point compare the integrated callback path on/off with the *same* final
index layout and priority-1 writer, fresh DB clones, the same upstream query
set, and `flock /tmp/opencode/crafting-memory-live.lock` around each run.
Check exact process peak and native high-water RSS, last region ready, DB
backlog/drain, errors/retries and completion counts. The single-region replay
does not establish cross-region queue bounds or peak production RSS.

## Direct SDK speed comparison

| SDK work (elapsed; lower is faster) | Pin `cbd072ad` | Segmented draft | Compact `f166a632` |
| --- | ---: | ---: | ---: |
| Parse 444,916 initial locations | 5.50 ms | 1.48 ms | 1.41 ms |
| Apply + borrowed and owned callbacks for those rows | 4.50 ms | 3.98 ms | 1.47 ms |
| **Location snapshot: parse through callbacks** | **9.93 ms** | **5.53 ms (−44%)** | **2.87 ms (−71%)** |
| Synthetic one-row insert | 715 ns | 734 ns | 686 ns |
| Synthetic one delete/insert matched by PK | 718 ns | 753 ns | 712 ns |
| **Captured live transactions, mean per message** | **1,433 ns** | **1,689 ns (+18%)** | **1,392 ns (−3%)** |
| **Entire reframed stream including decompression** | **463.6 ms** | **488.8 ms (+5.4%)** | **447.0 ms (−3.6%)** |

Each entry is the median of six process means, not a request percentile.
Parse and apply medians need not sum to the median total. The draft lost on
mixed transactions in **all six** order blocks (+13% to +22%), and lost on
the complete stream in all six. Only seven captured table updates were for
`location_state`: charging every live table to optimize initial locations
is expensive. In a separate Heaptrack count for 10,000 synthetic PK pairs
plus warmup/setup, the draft made **150,183 allocation calls** vs **130,177**
on the pin and **130,181** on the compact commit. This is consistent with an
extra vector of segment handles on each side of the update.

The compact commit won the full stream in all six blocks (0.7–6.5% less
time); call small live-PK performance effectively unchanged. It retains the
ordinary `Vec` path for deltas and packs cacheless locations into 32 instead
of 64 bytes per row. All three builds produced matching borrowed/owned
checksums and matching callback counts. These results do not establish SDK
speed in cache-enabled builds, or PostgreSQL throughput or HTTP latency.

For this comparison the Rust SDK **and** `game_module` generated bindings are
compiled separately for each variant. The [driver](location-snapshot/sdk-speed/main.rs)
registers real borrowed and owned snapshot callbacks, plus lightweight location
row callbacks for transactions. An identical [offline context hook](location-snapshot/sdk-speed/context.rs)
in each scratch SDK constructs channels without a socket, registers the
callbacks and calls the SDK's normal `apply_update`. This includes generated
table dispatch, cacheless diff construction, PK matching and callback delivery.
There is no claim index, PostgreSQL, worker queue, HTTP server or network.

* **Pin:** `cbd072ad`, the API's locked version.
* **Segmented draft:** the scratch `TableRows` patch on the pin; per-query
  wrapped vectors for **all** tables/updates, flattened back to `Vec<Row>` for
  an owned initial callback. This is **not** the location-only 128 KiB
  experiment above.
* **Compact commit:** local `f166a632`, on the same pin, with zero-sized
  cacheless row-byte storage and capped final streaming-field reservation.
  It still merges multi-query table vectors. The timing of the full stream
  includes both changes in the commit.

Same Rust 1.100 release profile, lock, native cacheless/Rustls and
streaming-decompression features. The runner pins each process to CPU 11 and
cycles through all six permutations of build order. Inputs are loaded before
timing; each process warms up before measurement. The snapshot case times
generated location-table parsing and apply/dispatch separately; **both**
listeners read and checksum every row. Live cases include V2 transaction
envelope parsing from plaintext BSATN. The mixed case covers all 124,637
transaction messages from the same region-14 recording, not just location
updates. The full pass starts at the compression tag and includes 124,644
messages (six snapshots, 124,637 transactions, one connection message);
gzip members were reframed from the plaintext capture, identically for every
build. Every table is parsed/applied; only location listeners are registered.

Reproduction: use a private `git archive` of `cbd072ad`, append `context.rs`
to `sdks/rust/src/db_connection.rs`, and compile `main.rs` as a release
binary depending on that path SDK and a copy of `game_module` bound to the
same path SDK. Keep that driver, lock, hook, and generated module identical
across `base`, `segmented` (apply `measured-segmented.patch` to the pin) and
`compact` (the four SDK files changed in `f166a632` relative to the pin).
The scratch draft needed a missing `impl` delimiter and a generic `Default`
implementation fixed to compile. This native cacheless build check does not
validate public API compatibility or all feature combinations of the draft.
With those executable names in `$bins`:

```sh
python3 location-snapshot/sdk-speed/measure.py "$bins" "$LOCATION_FIXTURE" \
    "$LOCATION_CAPTURE" "$wire14" 11
```

`wire14` is the region-14 `STDBCAP1` capture reframed with the earlier replay
`prepare` tool. SHA-256 `c5c7878915085400621d32396d72a8d93c37ca80e6e2fc13859a3613a3bb3997`.
Local evidence and the measured SDK diff are in
`rust/api-server/target/location-replay-EnFglY/sdk-speed/`, including all 90
process summaries and the separate allocation-count prints. No live server
profiling was used.
