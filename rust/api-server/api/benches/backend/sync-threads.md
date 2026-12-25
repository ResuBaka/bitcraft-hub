# SpacetimeDB scheduling experiments

The [full server replay](service.md) uses the real API, including its
multithreaded HTTP runtime, two client WebSockets and a disposable
TimescaleDB. The question here is whether keeping the upstream SDK and its
consumers together reduces the cost of waking a worker on another core.

**Recommendation:** leave scheduling shared. A single sync thread saved
CPU but slowed burst recovery and increased memory and HTTP tail latency.
The best CPU/latency trade-off in this fixture was shared scheduling with
serial frame decoding. Verify that result across multiple busy regions and
durable storage before changing the SDK feature. The two subscribers tested
notification delivery; the replay gives no evidence that client WebSockets
need their own thread. It did not benchmark a separate client runtime.

## What ran where

* `pool`: unmodified `762159328` with the pinned SDK's bounded parallel
  frame decoding, shared Tokio runtime and Tokio worker queues.
* `serial`: disabled the SDK `parallel-frame-decoding` feature in a
  separate build, retaining native gzip and streaming decompression.
* `serial-all`: one Tokio current-thread runtime for regional/global
  connections, parsing, callbacks, table workers and their asynchronous
  database writers. The SDK calls `block_in_place` during `build()`, so
  the prototype ran the handshake through that runtime's `spawn_blocking`.
  The resulting SDK tasks used the dedicated runtime.
* `serial-sdk` and `serial-workers`: moved just the connections (including
  callbacks) or just the table workers and writers, respectively. Used
  `TaskTracker::spawn_on` so the same shutdown trackers covered both pools.
* `burst-*`: same split experiments with SDK parallel decoding enabled.
  At least 32 short frames can trigger a blocking job, up to four at once
  across connections. This uses more than one CPU during catch-up.
* `trial-shared`, `trial-1`, `trial-2`: the opt-in `sync_threads` code
  with the setting omitted, set to one, or set to two. The dedicated
  runtime uses Tokio's multithread scheduler even for one async worker.
  This supports the SDK's blocking handshake without changing connection
  setup. `bitcraft-sync` CPU includes blocking tasks on the same runtime.
* `writer-all`: like `burst-all` with separate XP, inventory, location,
  player, claim and event persistence workers returned to the main pool.
  `writer-sdk` also returned SDK socket I/O and parsing to the main pool,
  keeping callbacks and table processing together on one thread. Workers
  with inline SQL still run that SQL on their own runtime.

Only the `trial` configuration is selectable at runtime. The other
variants were temporary research builds. To reproduce the shared serial
build, omit `parallel-frame-decoding` from the SDK features in the
workspace `Cargo.toml` in a separate checkout and build the same binary.

The scheduling experiments leave the server on CPUs 0–7 and PostgreSQL on
8–15 (`throughput`). The OS can migrate a sync worker among these API CPUs.
No CPU is reserved. The normal server still handles the HTTP listener,
outbound broadcaster and client sockets. Existing Rayon and blocking work
can also run concurrently. No experiment changed the PostgreSQL connection
limit, write batching, worker channels, or player deletion grace period.

## Reading the results

The [phase data](sync-threads.csv) are from development builds with the
workspace's optimization settings. Each run starts empty and then restarts
against its own populated database. Sum cold and warm elapsed time, API CPU
and voluntary switches within a run. For memory, HTTP p95 and the time both
sockets received their first XP notification, use the larger phase value.
Use medians of these run statistics when there are repeats. `updates_s`
measures when the harness first observed the expected XP update count;
`elapsed_s` measures through the last observed database statement. Both
start at launch. A small difference at the end of paced delivery can be
within the roughly 40 ms polling interval.

The initial Docker volume runs had high disk contention (mean WAL sync
latencies in the tens of milliseconds). The following CPU comparisons
use a non-durable tmpfs cluster with the same PostgreSQL settings to reduce
that noise. Do not compare their elapsed times to the durable-storage
benchmarks. These are exploratory runs of one recorded region. Global and
map resource connections, simultaneous catch-up of multiple regions,
real WAN delays and high client fan-out are outside this fixture.

## Initial screen (`threaddry` and `threadpace`)

| Five live passes per phase, tmpfs | Runs | Elapsed s | API CPU s | Voluntary switches | Peak MiB | HTTP p95 ms | Both XP sockets s |
|---|---:|---:|---:|---:|---:|---:|---:|
| Shared (`pool`) | 2 | 2.618 | 7.80 | 455,004 | 490 | 5.38 | 0.80 |
| Shared, serial decode | 1 | 2.610 | 6.11 | 414,918 | 468 | 4.88 | 0.79 |
| One sync thread, serial decode | 1 | 4.357 | 4.66 | 13,716 | 790 | 45.36 | 1.38 |
| One sync worker, parallel decode | 1 | 4.288 | 5.76 | 18,239 | 918 | 5.29 | 1.62 |
| One SDK worker, parallel decode | 1 | 3.557 | 7.82 | 592,938 | 899 | 6.35 | 1.04 |
| One table worker thread, parallel decode | 1 | 2.796 | 7.13 | 158,863 | 522 | 19.68 | 0.91 |

With one pass paced at 25,000 frames/s, `serial-all` kept up (10.583 s
versus 10.718 s shared) and used 1.90 versus 2.63 API CPU seconds. HTTP
p95 rose from 7.44 to 28.98 ms. Requests start as soon as the region is
ready; they overlap pending snapshot writes. Cold response bytes vary
with catalog readiness, so neither the HTTP results nor the whole-process
CPU samples isolate a fixed amount of HTTP work. Shared resources such as
the database pool still matter even with independent schedulers.

Fewer switches alone did not predict better throughput. Grouping all work
on one thread delayed the final XP callbacks during the five-pass burst
(4.10 s versus 2.14 s across the two launches). On disk the same direction
held (4.06 s versus 2.01 s). Moving just the SDK can increase switches:
the channel between callbacks and table workers still crosses runtimes.

## Follow-up

The five-pass `threadtrial` series ran shared, one, two, two, one, shared.
The first control used `pool` and the last used `trial-shared`. Both used
7.68 CPU seconds. Figures below combine **all** completed five-pass tmpfs
runs of each variant, including the initial screen. Shared combines `pool`
and `trial-shared`. HTTP p99 is for the smaller requests.

| Scheduling | Runs | Elapsed s | API CPU s | Voluntary switches | Peak MiB | HTTP p99 ms | Both XP sockets s |
|---|---:|---:|---:|---:|---:|---:|---:|
| Shared | 6 | 2.599 | 7.74 | 451,408 | 497 | 9.3 | 0.80 |
| Shared, serial decode | 3 | 2.630 | 6.14 | 397,538 | 475 | 9.4 | 0.79 |
| `sync_threads = 1` | 2 | 4.167 | 5.78 | 19,849 | 824 | 240.6 | 1.33 |
| `sync_threads = 2` | 2 | 3.071 | 6.62 | 126,652 | 630 | 23.6 | 0.84 |
| `writer-all` | 1 | 4.093 | 5.93 | 25,153 | 828 | 225.0 | 1.24 |
| `writer-sdk` | 1 | 2.840 | 6.37 | 30,994 | 531 | 53.8 | 0.87 |

With one worker, the cold HTTP p99 was 238.6 and 242.7 ms. Returning the
separate database writers to the main pool did little to reduce those
stalls. Shared scheduling with serial decoding saved 21% API CPU at a 1%
elapsed cost on tmpfs, though observing the final XP updates took 2.25 s
versus 2.11 s. On disk, one serial run took 5.34 s versus a shared median
of 4.23 s; the storage noise and small sample preclude a speedup claim.

With the same 25,000 frames/s pacing, `threadfinalpace` used 2.14 CPU
seconds with one worker and 2.25 with two. The one-worker warm phase
received all expected XP callbacks within 3 ms of the final send but the
last database statement came 2.00 s later. This is consistent with the
existing flush window. Its total was 12.66 s versus 10.65 s with two
workers and 10.67 s for the two shared controls in that series. Queue
samples were empty at database quiet, with no sampled send errors in
any instrumented run. Blank queue fields predate that instrumentation.

## Correctness and scope

Across 35 completed cold/warm runs the four state and two event checksums
matched for each pass count and phase. Every phase received both post-commit
XP notifications and exited successfully after the normal drain. XP
location attribution is timing-dependent and excluded from the delta
checksum. A separate local handshake test returned HTTP 503 on the first
attempt with `sync_threads = 1`. The region appeared disconnected through
HTTP, retried after 34 s cold and 40 s warm, and completed both replays
with matching checksums. These injected delays are excluded from the CSV.

Only complete runs are included. A migration failure interrupted the
`threadwriter` series after two complete runs. A later fresh cluster
reported a deadlock in `m20261101_000003_unify_experience_history` before
replay. The remaining comparisons succeeded on new disposable clusters;
no migrations were changed.

Executable SHA-256:

* `pool`: `e64b62d02f317a7fca5bfda1a9084c7201d523e986d28469e8062ac73d628faf`
* `serial*`: `d157bce9338d4a9cb51a524af00b82d7f38e35a7498753926445d9dd0aa02165`
* `burst*`: `30b0905a6385431bc3b82faad52bacd8f50d0939cc7886cb0f7b2d2b7c11ba6d`
* `trial*`: `dc1ccbfb48a0cc2f78b011466e7a13a949e4b7ab19f8bc454fdbcbcfbb3d7a78`
* `writer*`: `3a19f5ad6472476b54038f0858441c841ef396f1372b3b451d9eb74ef1fcb5cf`
