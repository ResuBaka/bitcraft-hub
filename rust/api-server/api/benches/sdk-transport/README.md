# SpacetimeDB SDK receive transport — loopback, 2026-11-23

**Keep the default unbuffered Rustls/ring transport. Share the connector for
reconnects.** TLS setup plus handshake on the second connection fell from
**898 to 226 µs** (median of paired phase sums); all five shared sessions
resumed, and all five fresh-config ring sessions did a full handshake. This is
a same-host, ticket-accepting server with negligible network RTT. Different
endpoints or server ticket policies may allow config reuse without resumption.

This probe exercises the socket stack used by the API's SDK pin `d83d75e8`:
`TcpStream` → optional TLS → `tokio-websockets::ClientBuilder::connect_on`.
The benchmark stops when the client has assembled a complete binary message.
The [SDK parser replay](../sdk-location-snapshot.md#direct-sdk-speed-comparison)
starts on the other side of that boundary. Neither benchmark measures the full
API's time to readiness.

## Results

| Client transport | Snapshot client CPU ms/MiB | Snapshot MiB/s | Paced live p99 µs (range across runs) | Config setup µs | TLS handshake µs |
|---|---:|---:|---:|---:|---:|
| WS control | 0.106 | 6,833 | 508 (313–678) | — | — |
| WSS ring, fresh config (API default) | 0.270 | 2,897 | 607 (404–787) | 486 | 388 |
| WSS native TLS, 16 KiB buffer | 1.889 | 430 | 571 (364–894) | 6,377 | 660 |
| WSS ring, 64 KiB buffer | 0.265 | 3,237 | 507 (312–973) | 482 | 334 |
| WSS ring, shared connector | 0.274 | 2,887 | 461 (388–884) | <1 | 226 |

All secure runs negotiated TLS 1.3, AES-256-GCM. Buffered native TLS used
about **7×** the client CPU of raw ring in this test. This is a comparison of
the complete client stacks on this host, not a standalone cipher benchmark.
The 64 KiB ring buffer raised median bulk throughput, but used less CPU in
only three of five blocks; small-message p99 ranges overlap widely. That
doesn't justify a default buffer change for this API.

In absolute terms, the default ring path cost about **1.3 ms more client CPU
than WS per region-14 snapshot set**: `(0.2701 − 0.1063) × 7.77 MiB`. This is
the measured TLS transport increment, not a prediction for WAN latency.
For ingestion throughput, profile decompression and BSATN dispatch next. For
reconnects, expose app-owned connector reuse in the SDK builder so the API
can share it across regional connections and replace it when trust settings
change. Confirm resumption on the actual endpoints before projecting a saving.

## Open-connection tuning: cipher preference vs. flush policy

**For small updates, flush once for the messages that are already ready. Keep
the current cipher preference.** We varied these separately in 50 release
runs on the same host. Each client received 64 snapshot passes, then 8,192
small messages (the same 2,048 transaction sizes repeated four times). Every
500 µs sleep was followed by a group of eight ready messages, whether flushed
individually or together; neither sender waited for a group to fill. Each
message kept its own WebSocket boundary and sequence check. The server reported
the negotiated cipher, and the runner rejected mismatches.

| Transport / ready-group flush | Snapshot CPU ms/MiB | Live client CPU µs/message | Group-ready to received p99 µs |
|---|---:|---:|---:|
| WS / each message | 0.090 | 1.984 | 417 |
| WS / once per group | 0.091 | 0.844 | 476 |
| TLS 1.3 AES-256-GCM / each message | 0.258 | 2.453 | 548 |
| TLS 1.3 AES-256-GCM / once per group | 0.254 | 1.142 | 526 |
| TLS 1.3 AES-128-GCM preferred / each message | 0.245 | 2.444 | 563 |

Medians across ten order-balanced blocks (five rotations and their reverses).
The flush policy changes only the small-message phase. Both sides use the same
snapshot path within each transport; differences there between flush arms give
a sense of run-to-run noise.

* Group flushing saved client CPU in **10/10** blocks, for both WS and WSS.
  Of the ~53% lower WSS CPU, much is common socket/framing work: plain WS
  improved too. Comparing WSS minus WS within each block, the median extra
  CPU for the encrypted path was **0.459 → 0.279 µs/message**. This is a
  transport comparison, not an isolated cost of encryption. The p99 ranges
  overlapped; it does not establish a latency improvement.
* The [pinned SpacetimeDB server's send loop](https://github.com/ResuBaka/SpacetimeDB/blob/d83d75e88d363d31e9fd20f5f41203cbca1f280b/crates/client-api/src/routes/subscribe.rs#L1251-L1389)
  already drains up to eight ready frames, feeds them, then flushes. This
  experiment quantifies the cost of a flush-per-message sender; it is **not**
  a further 53% saving available to the receiving SDK. If investigating the
  real upstream, measure actual frames per flush and where TLS terminates.
  A TLS-terminating proxy can change write boundaries. Do not introduce a
  batching timer based on an already-ready-burst experiment.
* Preferring AES-128-GCM in the **client's** ring provider (all other suites
  kept as fallbacks) reduced snapshot CPU in only **5/10** paired blocks.
  Median paired saving was **0.0023 ms/MiB**, or ~0.02 ms for this snapshot
  set. The difference between the two unpaired medians overstates the effect.
  No reason here to change the SDK's default cipher order.

## Workload

* The driver reads only the message type and original compressed wire length
  from the existing region-14 `STDBCAP1` capture. The loopback sender generates
  opaque bytes of those sizes: six initial subscription messages totaling
  8,144,930 bytes, repeated 16 times per connection (~124 MiB). The largest
  message is 7,331,181 bytes. No capture payload, token, or private key is
  needed in the source tree.
* After the client acknowledges the snapshot phase, the sender sends 2,048
  messages sized like the first captured transactions, sleeping 500 µs before
  each send. The embedded Linux monotonic timestamp measures from just before
  `send` until the client receives the complete message. This includes sender
  and receiver scheduling. These are **paced probes**, not the original
  arrival times or an application callback percentile.
* Separate single-threaded release processes pinned to cores 10 and 11 on an
  AMD Ryzen 9 9950X3D. The same `tokio-websockets` server and, for WSS, the
  same Rustls/ring server configuration serve every arm. The client compares
  raw TCP, ring over TCP, native TLS over a 16 KiB ciphertext `BufReader`
  (Linux system OpenSSL 4.1.0), and ring over a 64 KiB ciphertext `BufReader`.
  A fifth arm reuses the ring connector, otherwise identical to unbuffered ring.
* Each process makes two connections to the same endpoint, the first to prime
  the session. Connector setup and TLS negotiation on the second connection
  exclude TCP connect and HTTP upgrade. Verification uses the host CA bundle
  plus a temporary local CA; the server certificate is valid for `localhost`.
  No certificate checks are disabled. The client checks Rustls' handshake kind,
  and checks message types, lengths, order and markers on every measured pass.
* Five order blocks rotate which mode goes first. CPU is current **client thread
  CPU time**, per MiB of message payload. MiB/s uses elapsed time including
  the sender. No decompression, BSATN parse, SDK callbacks or database writes
  run in either process. The compressed message *sizes* are from production;
  RTT, packetization, record boundaries, CPU and offered load are local.

## Reproduce

From this directory, on Linux with Python 3, `taskset`, OpenSSL CLI and a
system CA bundle. Choose two available, distinct physical cores. The standalone
manifest/lock keep the probe out of API production builds.

```sh
cargo build --release --locked
python3 measure.py "$REGION14_CAPTURE" ./target/release/sdk-transport 10 11 > samples.jsonl
python3 measure.py "$REGION14_CAPTURE" ./target/release/sdk-transport 10 11 --tuning > tuning.jsonl
```

`samples.jsonl` contains one result per process, including the negotiated TLS
version/cipher for secure arms. Take the median of each metric by `mode`;
`live_p99_us` is a per-process p99, so report the median of five p99s.
