# Bitcraft Hub

> Not affiliated with Clockwork Labs
 
> This project is a work in progress and is not yet ready for production use. On that note we currently do not have an easy setup for contributing to this project. As you need to have all the game database state.

## Service needed to run

### Client

* Api (rust/api-server)

### Server
* Bitcraft Online (SpacetimeDB)
* TimescaleDB (Postgress)

# Setup

## Desktop proof of concept

The [Rune desktop app](rust/desktop/) opens directly to Account Overview. Run
`cargo run --locked --manifest-path rust/desktop/Cargo.toml` and choose **Try preview**
to explore it without a server.

## Frontend

We are using **Bun** for the frontend part which can be found in the frontend folder.

Make sure to install the dependencies:

```bash
bun install
```

### Development Server

Start the development server on `http://localhost:3000`:

```bash
bun run dev
```

Nuxt DevTools are off by default to keep local browser profiling representative.
Run `NUXT_DEVTOOLS_ENABLED=true bun run dev` if you need the DevTools overlay.

### Production

Build the application for production:

```bash
bun run build
```

Start the production server:

```bash
bun run .output/server/index.mjs
```

## Backend

We are using **Rust** for the frontend part which can be found in the rust/api-server folder.

The PostgreSQL migrations install the `pg_trgm` extension for search indexes.
The database user needs `CREATE` permission on the database, or an administrator
must install the extension beforehand with `CREATE EXTENSION IF NOT EXISTS pg_trgm`.

To get the default config you can run the command bellow.

```bash
cargo run -- print-config --format toml --show-default
```

With this you need to create the **config** folder and create the **config.toml** with the content from the command above.  
In there you need to change the following values:
```toml
[database]
url = "" 

[spacetimedb]
domain = "localhost"
protocol = "https://"
# Optional: add the region number to this base port. If omitted, no port is appended.
# base_port = 3000
# Set this to the global module name (no regional port offset).
# database = "idc-global"
databases = []
password = ""
websocket_protocol = "wss://"
cleanup = false
```

The optional base port can also be set with the environment variable
`BITCRAFT_HUB_API__SPACETIMEDB__BASE_PORT`.

### Development Server

Start the development server on `http://localhost:8080`:

```bash
cargo run -- serve
```

### Production

Build the application for production:

```bash
cargo build --release
```

#### Database worker batching

Live ingestion workers flush pending database writes after **2 seconds** from
the first row, or earlier when the worker's batch is full. Configure the
window in milliseconds with `BITCRAFT_HUB_API__DATABASE__WORKER_FLUSH_MS`.
Graceful shutdown drains accepted rows and flushes partial batches without
waiting for that timer. A crash can still lose queued rows. Craft and claim
event writers expose `worker_db_flush_rows` to measure the resulting SQL batch sizes.

Player and username removals have a 30-second grace period for regional
transfers. On shutdown the workers flush confirmed removals and retain
unconfirmed rows in PostgreSQL. The next complete source snapshot checks
them again. A genuine deletion may remain visible until that snapshot and
another grace period have elapsed.

Inventory **snapshot** upserts flush at the existing 3,000-row comparison
boundary or earlier when the next changed row would put the estimated bind
payload over **1 MiB**. Configure the byte budget with
`BITCRAFT_HUB_API__DATABASE__INVENTORY_SNAPSHOT_WRITE_BYTES` (positive integer).
A single oversized inventory is written alone and counted in
`inventory_snapshot_oversize_rows_total`. This is a per-statement budget, not
a limit on snapshot read buffers or live-update queues. Live inventory upserts
use the same `UNNEST` statement and byte budget. If a live flush needs multiple
statements, they commit together or all roll back.

#### WebSocket startup

After migrations, the API opens the global SpacetimeDB connection and up to
`handshake_slots` regional connections while `fill_state_from_db` loads caches and rankings
from PostgreSQL. The sockets process handshake and disconnect events during
that load. Table subscriptions and HTTP serving start only after the load
succeeds, so live updates cannot be overwritten by the startup reads.
Ranking reconstruction begins as soon as the player and skill streams
finish. Independent caches can load alongside it. The global connection
looks up existing PostgreSQL partitions during startup and adds any
cache-only regions after the baseline is ready.

By default, upstream synchronization shares the server's Tokio runtime.
For experiments, `sync_threads = 1` under `[spacetimedb]` (or
`BITCRAFT_HUB_API__SPACETIMEDB__SYNC_THREADS=1`) gives the global and
regional SDK connections, table workers and their database writers a
separate runtime with one async worker. A larger positive value gives it
more workers. Omit the setting to restore shared scheduling. HTTP, client
WebSockets, broadcasting and the separate map resource sync stay on the
main runtime. This does not pin a CPU or limit SDK burst decoding, blocking
operations or Rayon. The [replay results](rust/api-server/api/benches/backend/sync-threads.md)
show lower CPU use but slower catch-up and longer HTTP tail latency.

Two positive limits under `[spacetimedb]` control regional startup. Both default to `3`:

- `handshake_slots` (`BITCRAFT_HUB_API__SPACETIMEDB__HANDSHAKE_SLOTS`) limits
  how many regions can connect or wait for a snapshot slot at once.
- `startup_slots` (`BITCRAFT_HUB_API__SPACETIMEDB__STARTUP_SLOTS`) limits
  how many regional initial snapshots can load at once.

With `handshake_slots = 2` and `startup_slots = 3`, three regions can load
snapshots while two more connect and wait to subscribe. First attempts acquire
handshake slots in configuration order. Reconnects share both limits. By default,
a region releases its snapshot slot after the core snapshot callbacks
finish or the attempt ends. Set both limits to `1` for serial startup on
smaller hosts. The global connection uses no regional slots.

The API requests the core snapshot first, with a 180-second deadline.
Equipment presets, activity, health/stamina/buffs and character stats
become available independently. An optional reply still missing 30 seconds
after core readiness triggers a warning. Late replies still apply on the
same connection. `region-status` reports core readiness.

A regional disconnect preserves its last in-memory snapshot. The API pauses
live player updates for that region and excludes its stale claim index from XP
attribution. A retry resets the region only after authentication and snapshot
admission, just before subscribing. Data can be briefly unavailable while the
replacement loads. If that load fails, the previous snapshot is already gone.

`GET /api/bitcraft/region-status` and the `region_status` WebSocket topic return
the same lists of `disconnected` and `syncing` region numbers. Subscribers get
a `RegionStatus` event immediately and on changes. Without this feed, visible
browser tabs check the HTTP endpoint every 30 seconds.

On memory-constrained hosts, set `wait_for_resource_health = true` under
`[spacetimedb]` to hold each slot until the worker also finishes any initial
resource-health snapshot queued by that attempt. This bounds concurrent
snapshots but can delay **all tables** in later regions by minutes during a
cold backfill. Subscribed regions continue processing live events.

**Timing an upgrade.** Use the timestamp of `Starting up server` as the
baseline. `App state ready` includes the migration check and cache load.
For each `Regional subscription ready`, `wait_ms` measures the wait for a
snapshot slot after authentication and cache loading, and `elapsed_ms`
measures admission through the SDK callbacks. At that point live traffic
can flow while database workers are still applying snapshots. The global
connection logs dispatch of shared tables and player names separately from
the empire snapshot commit.

Check `Reconciled staged resource health snapshot` and, with map sync enabled,
`Loaded atlas resource subscription snapshot` for **each** region. These
follow their respective commits. Health snapshots bypass the live batch
timer. The `worker_initial_queue_seconds` and `worker_initial_processing_seconds`
metrics for `worker="resource_health_state"` are available with either
setting of `wait_for_resource_health`. Atlas `writer_wait_ms` measures time
waiting for the previous region's transaction. Other table workers can
still be writing; see the [restart replay](rust/api-server/api/benches/backend/service.md#snapshot-only-restarts)
for how to measure the last database activity under a fixed workload.

When `[spacetimedb].database` is set, the global connection supplies the shared
description tables (including equipment, tools, food and buffs), player names,
claim records, building nicknames and player housing. Player names are joined
to `user_state` and `user_region_state` so their region follows transfers.
With only regional databases configured, the first region supplies the
descriptions and each region supplies its own state.

After a reconnect, a complete snapshot of a shared table removes rows deleted
while offline from its PostgreSQL mirror and corresponding API cache. For
claims, building nicknames and regional housing, removal is limited to the
region being synced.
Claim-tech changes refresh the API cache without a restart.

Table declarations alone do not establish replication: BitCraftPublic's
`global_module/src/messages/components.rs` links to the regional definitions.
`game/src/game/reducer_helpers/building_helpers.rs` shares waystones rather
than all buildings and locations, and `claim_set_member_permissions.rs`
writes permission edits only in the region. Buildings, locations, claim
membership, and claim-local supplies, research and events are therefore read
from the regions.

#### Empire read models

Browse `/empires` to search by empire or capital and sort by territory,
membership, or name. `/empires/{id}` shows the roster, settlements, resources,
and the 15 latest notifications. The corresponding read endpoints are
`GET /api/bitcraft/empires` and `GET /api/bitcraft/empires/{id}`. They return
entity IDs as decimal strings so links retain their full precision.

The Watchtowers section on each empire profile links to `/watchtowers/{id}`
(`GET /api/bitcraft/watchtowers/{id}`). It shows energy, upkeep per decay
tick, controlled versus assigned chunks, siege marks, and the forces on each
side of an active siege. Former towers stay accessible after transfer or removal.
The time-to-empty estimate assumes no refills and unchanged upkeep. It uses
`ceil(energy / upkeep)` ticks at the global `parameters_desc` version 0 decay
interval. “Empty by” shows the estimated date and time in the viewer’s local time zone from the latest
reading. It is an upper bound because the next tick may be imminent.
Inactive towers and towers under active siege do not pay upkeep.

`watchtower_history` records a baseline when the migration runs, then records
changes to tower and siege rows in the same transaction as the mirror write.
Observation times are local ingestion times, not inferred game-event times.
Unchanged reconnect snapshots add no entries. Request older observations with
`?before={next_before}`. The separate location feed shows up to 25 retained
game reports for the same large map tile; those reports do not carry a tower ID.

With live updates enabled, `[spacetimedb].database` selects the authoritative
global module. Each successful subscription reconciles the PostgreSQL mirror,
including rows removed while offline. A single writer processes empire
messages in order. One additional message may wait in its queue while the
SDK processes the directory and shared tables. The writer drains before
reconnecting; a failed write stops that connection for a fresh snapshot.
Under `rust/api-server`, `entity/src/empire.rs`
defines the mirror tables, `entity/src/empire/views.rs` defines the response
types, and `service/src/query/{empires,watchtowers}.rs` contains their read queries.
Useful joins for the frontend:

| Feature | Tables and keys |
| --- | --- |
| Identity and emblem | `empire_state.entity_id` → `empire_emblem_state.entity_id` and `empire_directive_state.entity_id`. Icon and shape both reference `empire_icon_desc`; the two colors reference `empire_color_desc`. |
| Roster | Join `empire_player_data_state.entity_id` to `player_username_state.entity_id` for names. Join `empire_rank_state` on **both** `empire_entity_id` and `rank`; `empire_rank_desc` supplies defaults. Rank 0 is emperor. |
| Settlements | `empire_settlement_state` is keyed by `building_entity_id`. Join `claim_entity_id` to `claim_state.entity_id` for the settlement name and region. |
| Territory | `empire_chunk_state.chunk_index` identifies the chunk; `watchtower_entity_id` joins to `empire_node_state.entity_id`. An owner of 0 means unclaimed. `empire_territory_desc` defines territory thresholds. |
| Sieges and supplies | `empire_node_siege_state.building_entity_id` identifies the contested building; `empire_siege_engine_state` maps the deployed engine to that building. `empire_foundry_state` tracks production and `empire_supplies_desc` gives energy by cargo ID. |
| Activity feed | Join `empire_notification_state` to `empire_notification_desc` by `notification_type` for the text template and replacement values. |

The mirror covers gameplay and display data. Server timers, name reservations
and per-player notification read cursors are not needed for these views.
BitCraftPublic also defines a membership blacklist, which is absent from this
project's checked-in global bindings.

#### SpacetimeDB SDK and WebSocket TLS

The API pins the [Rust SDK fork](https://github.com/ResuBaka/SpacetimeDB)
in `rust/api-server/Cargo.toml`. Its `parallel-frame-decoding` feature
offloads bursts of at least 32 short frames, with up to four concurrent
decode jobs shared across connections. Smaller bursts and overflow stay on
the connection task. All messages are delivered in wire order.
Capture and debug logging use serial decoding. The local `tokio-websockets`
patch releases oversized read buffers after snapshots.

When regenerating regional and global bindings, check that row types shared
with private staging tables retain all public indexed columns. Keep the
existing per-type query helpers if the CLI drops those indexes.

The SpacetimeDB SDK uses `tokio-websockets`. For `wss://`, the API defaults
to Rustls with ring and the platform certificate verifier over raw TCP.
Disable the default feature to use native TLS with a 16 KiB TCP read buffer.
Plain `ws://` connections use raw TCP in either build. From `rust/api-server`:

```bash
cargo build --release --locked
cargo build --release --locked --no-default-features
```

Run only one ingestion process against the benchmark database at a time.

Upstream SpacetimeDB message compression defaults to `gzip`. On a fast link,
set `BITCRAFT_HUB_API__SPACETIMEDB__COMPRESSION=none` to trade bandwidth for
lower decoder CPU. You can also select `brotli`, or `zstd` if the upstream
server supports it. This applies
to global and regional connections, including reconnects; TLS is independent.
The [region-14 decoder replay](rust/api-server/api/benches/sdk-decode/README.md)
measured 1.90× the application payload bytes with `none`.

For a BSATN replay fixture, create a private directory (`mkdir -m 700`) and
set `BITCRAFT_HUB_API__SPACETIMEDB__REGION_CAPTURE_DIR` to its absolute path.
Each regional connection writes a separate `region-<number>-*.capture` file
(512 MiB limit); the global connection is excluded. Unset the setting before
timing the live API, since recording adds decompression and disk writes.
Files contain decompressed BSATN and can include authentication tokens. Keep
them private. See `sdks/rust/BSATN_CAPTURE.md` in the SDK fork for the format.

### Browser WebSocket encoding

The main `/websocket` endpoint supports these application messages:

| Query | Client commands | Server events |
| --- | --- | --- |
| `encoding=Json` (API default) | JSON text | JSON text |
| `encoding=MessagePack` (frontend default) | JSON text | MessagePack binary |
| `encoding=Protobuf` | Protobuf binary | Protobuf binary |

To enable Protobuf, deploy the API first, then set
`NUXT_PUBLIC_API_WEBSOCKET_ENCODING=Protobuf` on the Nuxt frontend and restart
it. The store loads the codec before connecting and decodes each event
synchronously. HTTP and the separate Atlas streams use their own formats.

Each binary Protobuf message contains one `ClientFrame` or `ServerFrame`
from [websocket.proto](rust/api-server/api/src/websocket/protobuf/websocket.proto).
Use `binaryType = "arraybuffer"` in browsers. No additional length prefix is
needed. The generated decoder uses `bigint` for 64-bit fields. Keep tag
numbers stable, reserve removed tags, and update the Rust and TypeScript
adapters when adding an event. Generated files are checked in. To regenerate
after a schema edit, install `protoc`, run `bun install` in `frontend/`, then
from the repository root:

```sh
(cd rust/api-server && cargo run --locked -p api --example generate_websocket --features tokio-worker-queues,spacetimedb-tokio-websockets-rustls)
(cd frontend && bun run generate:websocket)
```

#### WebSocket compatibility and website updates

The main browser socket retries unexpected disconnects indefinitely while
enabled. The randomized delay starts at 0.75–1 second and doubles up to a
15-second cap. Opening a connection resets the delay and restores topics.

The browser includes the generated package in its connection URL:
`/websocket?encoding=Protobuf&protocol=bitcraft.websocket.v1`. An omitted
protocol means v1. Adding optional fields or new event tags is compatible;
older clients ignore unknown tags. Only change the package for a breaking
wire or semantic change. Update `PROTOCOL` and the generated Rust filename
in `websocket/protobuf/mod.rs` and regenerate both bindings together.

On a mismatch the API closes the socket **before** sending any events, with
code `4001` and the supported package as the reason. The website reconnects
using MessagePack and restores its subscriptions. While on this fallback
it checks the website's uncached `/websocket-version` route immediately and
once per minute. Route this path to Nuxt, not the WebSocket proxy. As soon
as a different website build supports the requested package (or defaults to
MessagePack), the tab reloads its current URL once per target build. This
also recovers tabs that can no longer download their original codec chunk.

Compatible builds use Nuxt's normal update behavior on navigation. No
per-message version, client registry, or synchronized deployment is needed.

### WebSocket traffic metrics

The client-facing `/websocket` negotiates `permessage-deflate` with clients
that offer it. Compression starts at 16 payload bytes for Protobuf and 32
for JSON and MessagePack. Clients without compression support can still
connect. Reverse proxies should use an HTTP/1.1 upgrade to the API for this
route.

The API's `/metrics` endpoint exposes `websocket_outbound_messages_total` and
`websocket_outbound_payload_bytes_total` for the client-facing `/websocket`.
Both are labeled by `message_type` (the protocol's `t` tag) and `encoding`
(`json`, `messagepack` or `protobuf`). Metrics count each successful write once per
recipient, including direct replies. A series appears once a message of that
type and encoding has been written. Byte counts cover the serialized application
payload **before compression**, not WebSocket framing, control frames, TLS, or
TCP overhead. Use network counters to measure wire savings. The upstream
SpacetimeDB connection is not included.

In Prometheus, rank message types by payload bytes per second to find the
largest contributors:

```promql
topk(10, sum by (message_type) (rate(websocket_outbound_payload_bytes_total[5m])))
```

To tell large payloads apart from frequent messages, compare that with average
bytes per message by type and encoding:

```promql
sum by (message_type, encoding) (rate(websocket_outbound_payload_bytes_total[5m]))
/
sum by (message_type, encoding) (rate(websocket_outbound_messages_total[5m]))
```

### Live leaderboards

The leaderboard page loads the menu from `/leaderboard/boards` and requests
only the selected board from `/leaderboard/boards/{id}`. Its WebSocket
subscription is `leaderboard_delta.<id>`. `LeaderboardBoardDelta` carries only
changed rows, plus the new order if ranks or membership change. The client
checks the epoch and base revision before applying it. `SyncLeaderboardBoard`
requests a catch-up delta using a short, bounded history or a full
`LeaderboardBoardReset` snapshot when the base is missing or a snapshot is
smaller. The legacy `/leaderboard` endpoint and the `leaderboard` and
`leaderboard_board.<id>` WebSocket topics remain available for older clients.

### Live player presence

The claim, player, and account overview pages use `player_presence.<player-id>`
for live sign-in changes. `PlayerPresenceChanged` contains just the player ID
and online status. Playtime is read from the HTTP snapshot, and the legacy
`player_state` topic remains available for older clients.
