# Live API: XP category index and native small gzip

The XP-only build (`163f296cf9fd4e3ea7d0946a2cf43f555b40e6ee`, PID
334105) embedded `SkillDefinitions` and SDK `f22bb3201`, without libdeflate.
It supplied one complete 120-second pre-gzip window. A restart interrupted
its second window, which is excluded. Reference data for the two windows
before the category index are in [the previous profile](live-profile-borrowed-pair.md).

The XP-only window received 300,095 messages and 383,485 worker deliveries,
using 11.75 CPU seconds (39.15 CPU ms/1k messages; 30.64 ms/1k deliveries).
The two preceding windows pooled to 41.87 and 33.40 respectively. All had
ten databases, no initial events and no WebSocket client subscriptions.
Incoming mix varied; in the XP-only window RSS was falling and its six
20-second intervals ranged from 31.34 to 46.15 ms/1k. Category-scan stacks
containing a descriptor hash went from 11 and 5 samples before the index
to none, but the overall XP worker rose from 5.2–5.8% to 6.6% of weighted
user cycles. This is not a controlled full-service speedup. For a matched
experiment on the worker, see the [full XP replay](xp-category-index/README.md).

## After enabling native small gzip

PID 351360, build ID `681b3e715b2371bee2e47b330fd2fd916c8c3aef`, contained
SDK `33b669986`, `SkillDefinitions` and the native decoder. The 120 s profile
included actual calls to `libdeflate_gzip_decompress_ex`. Ten databases, zero
client subscriptions, zero initial events and no HTTP requests except metrics
scrapes in both windows.

| Metric | XP index only | XP index + native small gzip |
|---|---:|---:|
| Messages / worker receives | 300,095 / 383,485 | 293,873 / 369,894 |
| Process CPU s (user + system) | 11.75 (9.31 + 2.44) | 12.69 (9.78 + 2.91) |
| CPU ms/1,000 messages | 39.15 | 43.18 |
| CPU ms/1,000 worker receives | 30.64 | 34.31 |
| Bytes per message | 416.5 | 413.9 |
| Stacks under SDK wire decoder or native fast path, % user cycles | 12.27 | 9.80 |
| Stacks in Rust inflate/flate2, % user cycles | 6.31 | 0.52 |

Rust inflate alone no longer covers the full gzip cost. The native path,
including eligibility checks and work under that path, appeared in 5.21%
of sampled user cycles. The decoder union counts each stack only once.
RSS fell from 941 to 855 MiB in the new run. The observed whole-process
cost was 10.3% higher per message than the immediate pre-gzip window, but
the 20-second ranges overlapped. This is evidence of a working fast path,
not an isolated causal estimate or an end-to-end speedup. The controlled
[mixed-frame release replay](sdk-small-gzip-native/README.md) measured the latter
at the SDK callback boundary rather than at the service boundary.

Post-restart profile: `/tmp/opencode/api-native-gzip.vyw8qsjw/` (3,776 samples).

## Two new API experiments to benchmark

* **Send a compact old XP value for a single changed skill.** The listener
  currently clones both skill vectors; the worker then classifies their
  difference. Classify while the listener has both borrows and pass just
  `(index, old_quantity)` with the owned new stacks for the verified common
  case. Keep the full pair for all other shapes. In region 14 all 37,649
  matched XP updates qualified, avoiding an old-vector clone per update and
  752,980 copied elements. A Rust release pilot with captured old/new values,
  batches of 32, and a checksum of the affected old/new quantities measured
  **50.65 → 34.61 ns/update** (median paired −31.3%, 12/12 lower).
  This times classification, clones, staging, consumption and destruction in
  one thread, not the actual channel, callback scheduling or full handler.
  The next benchmark should include the producer and consumer, since this
  shifts classification onto the callback thread.
* **Coalesce progressive writes and progress notifications in one lookup.**
  Every progress-only update currently inserts into two maps by the same key.
  The fixture contained 48,601 such updates and 100 inserts and deletes each.
  A keyed-row/notification-marker pilot measured **22.22 → 13.34 ns/operation**
  (median paired −39.6%, 12/12 lower). It uses real keys and wire row payloads,
  a synthetic 180-event flush boundary, and no SQL or notification formatting.
  Last-row and progress checksums matched on the capture. Before adopting it,
  verify structural changes, delete/insert sequences, flush failures, snapshot
  boundaries, and delivery to clients subscribing mid-batch. Do not skip
  notification tracking merely because nobody is subscribed at receipt.

Live aggregates: `/tmp/opencode/api-xp-index.6lt3iwt6/summary.json`.
Pilot and timings: `/tmp/opencode/xp-live-leads.rs` and
`/tmp/opencode/xp-live-leads.samples`. Percentages above are paired comparisons;
the two stages are not additive measures of whole-API CPU.
