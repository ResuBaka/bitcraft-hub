# Compact XP updates: callback entry to completed worker handler

**Keep the existing full-row delivery for now.** The compact message saves
CPU in a ready burst, but at the recent live arrival rate the producer did
not get cheaper and there was no consistent callback-to-handler p99 win.
The pilot’s 31% improvement was for projection/staging, not this boundary.

| Delivery pattern | Producer CPU ns/update, base → compact | Worker CPU ns/update | Combined CPU, median paired change | Callback p99 µs | Callback entry → handler completion p99 µs |
|---|---:|---:|---:|---:|---:|
| One at a time, acknowledged | 2,019 → 2,024 | 2,665 → 2,625 | +0.04% (8/16 lower) | 5.62 → 5.56 | 10.23 → 9.95 |
| 32 ready, acknowledged per burst | 183 → 172 | 588 → 546 | **−7.52% (13/16 lower)** | 0.89 → 0.89 | 21.52 → 18.84 |
| Open loop at 675 updates/s | 4,306 → 4,436 | 7,010 → 6,788 | −2.23% (6/10 lower) | 8.73 → 8.89 | 65.31 → 70.29 |

CPU and wall-latency columns are medians across processes; percentages compare
adjacent pairs, not the independent medians. Burst end-to-end p99 was lower in
10/16 pairs and burst p95 in 15/16. At 675/s, producer CPU was **2.03% higher**
paired and end-to-end p99 **9.58% higher** paired (only 4/10 lower). Tail
times include thread wakeups and scheduling; this does not establish a live
p99 regression. A first [independent 16-pair run](initial-samples.jsonl)
also found a burst CPU win (−5.0%, 13/16), with singleton CPU flat.

## What ran

* The [scratch build](prepare.py) instantiates the current listener's update
  callback body with predecoded borrowed rows and `Event::Transaction`. It runs
  the real listener and send metrics, the shutdown-aware Tokio queue and the
  production `run_batched_worker` receive/select loop and receive metrics.
  The control uses `ExperienceStateWorker::process_message`. The candidate
  classifies borrowed stacks on the producer, sends the new row and just
  `(index, old_quantity)` for a verified single change, and runs the same
  single-skill handler logic. Other shapes enqueue the full pair and use the
  original handler. Both arms emit exactly one callback metric, send and
  receive per update; the harness checks the exported counters.
* The private region-14 wire file supplied 37,649 matched XP updates in
  their original FIFO order. Each changed one quantity among 20 stacks, so the
  candidate omitted 37,649 old vector clones (752,980 elements). **All
  37,649 XP-bearing transactions had one matched XP update** in this capture.
  That doesn't imply the shared queue never backs up across regions.
* Producer and consumer run on separate physical cores (4 and 6, Ryzen 9
  9950X3D); Rust 1.100.0, release opt-level 3, LTO off, mimalloc v3, SDK
  `33b669986`, real Prometheus recorder. CPU is Linux thread CPU summed over
  the two threads. It includes synchronization and wakeups, excludes blocked
  wall time, and is measured **without** per-update timestamps. Separate
  latency passes timestamp immediately before/after the callback and after
  worker handling; percentiles are computed per process, not pooled.
* Closed loop limits the producer to one or 32 outstanding updates; both arms
  pay for the harness acknowledgment once per group. Each process warms up;
  16 pairs alternate arm order and rotate scenario order. The open-loop runs
  release transaction groups to an absolute schedule without waiting for the
  worker. 675 updates/s approximates the [six-minute API profile](../live-profile-gzip-repeat.md)
  (242,501 XP updates/360 s). The ten adjacent pairs cover ten disjoint
  contiguous slices of the stream, all 37,649 updates per arm. **The rate,
  not the interarrival timestamps, is from the live server.** Paced producer
  CPU includes timer syscalls; compare arms within each scenario.
* Timed runs have no subscribed clients. The handler performs claim lookup,
  immediate board writes and pending history/upsert construction. Captured
  position changes are applied on the receiver thread in FIFO order; ranks
  are published at seed time then frozen for reproducibility. No sockets,
  SDK dispatch before callback entry, database flushes, or background ranking
  publisher CPU are in the timings. Only one regional producer is simulated.

## Correctness

Both arms reproduced all 37,649 ordered history entries (`b7e623ea527650bd`,
observation wall time excluded), the existing per-update leaderboard score
digest (`947a974b0863ea79`) and all **113,012** ordered notification payloads
(`6d5c24a6925b78e7`). Pending XP score/region checks also matched. A second
subscribed replay appended unchanged, reordered, multi-change, new missing
descriptor, removed-skill and single-skill-decrease cases and compared the
same outputs. Their throughput is not represented in the timed stream.

## Reproduce

On Linux with the private capture, run from this directory (pick two
available physical cores; `$out` must not already exist):

```sh
export XP_PRODUCER_CPU=4 XP_WORKER_CPU=6
python3 prepare.py "$out"
python3 build.py "$out"
python3 measure.py "$out/runner" "$WIRE" 16 > "$out/samples.jsonl"
python3 paced.py "$out/runner" "$WIRE" > "$out/paced.jsonl"
XP_PACED_CPU_ONLY=1 python3 paced.py "$out/runner" "$WIRE" > "$out/paced-cpu.jsonl"
python3 summary.py "$out/samples.jsonl" "$out/paced.jsonl" "$out/paced-cpu.jsonl"
```

[Closed-loop samples and parity](samples.jsonl) · [paced latency](paced.jsonl)
· [paced CPU](paced-cpu.jsonl) · [two-core harness](delivery.rs).
The projection and handler specialization are benchmark-only.
