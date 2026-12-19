# Native gzip: repeat live profile and next experiments

The November 23 restart changed the PID (351360 → 354330), not the debug ELF
build ID (`681b3e715b2371bee2e47b330fd2fd916c8c3aef`). Treat it as a
repeat measurement of SDK `33b669986` with native gzip and the XP category
index, not as an A/B of a new optimization. The [prior profile](live-profile-xp-and-gzip.md)
includes a 120-second window of this binary and a separate XP-only window.

## Six-minute result

PID 354330 served 900,252 incoming messages and 1,121,297 worker deliveries
in 360 s: **37.78 CPU s (0.105 cores), 41.97 CPU ms/1k incoming messages,
33.69 ms/1k worker deliveries**. The three consecutive 120 s windows used
42.37, 41.64 and 41.89 ms/1k incoming. The previous native run used 43.18;
the XP-only pre-gzip window used 39.15. Payload size was 413.71 vs 413.90 vs
416.54 bytes/message, respectively. Ten databases stayed connected, with no
initial events or WebSocket subscriptions. RSS fell from 868 MiB on the first
scrape to about 700–716 MiB after the first minute.

The union of SDK wire decode and the new native fast path appeared in **10.09%**
of weighted user cycles (vs 9.80% last native run and 12.27% pre-gzip);
Rust inflate appeared in only 0.41% (vs 0.52% and 6.31%). This corroborates
the shift in decoder work, but does not isolate a whole-process speedup from
the feature. The XP worker accounted for 6.53%, the callback registry's
string lookup 0.77% (50 samples), and inventory upsert statement construction
including JSON 0.75% (37 samples); inclusive percentages are not savings.
Profiling used `cycles:u`, 199 Hz and DWARF stacks as before; 7,685 samples.
Raw and normalized comparisons: `/tmp/opencode/api-gzip-long.y23f_es6/comparison.json`.

## New experiments

**Inventory pocket serialization.** A read-only WAL/tuple capture of the live
`inventory` writer supplied 27 complete flushes in 55 seconds: 5,949 rows,
64,833 empty and 64,100 occupied pockets. The existing fixed-array writer
uses `serde_json::to_string` per pocket vector. A release Rust probe compared
that with the same serializer writing to a pre-sized buffer, and a specialized
encoder for the current integer/bool/enum-only schema. All three produced the
same 10,514,732 output bytes, checked per row. The probe used the same
serialized field layout and serde_json version as the API, one system-allocator
process on CPU 5, twelve rotated pairs, four passes per sample. Actual DB
flush boundaries were retained; timing includes holding strings until the
end of each flush but excludes SQL construction, PostgreSQL and queue work.

| Encoder | Median CPU ns/row | Paired change |
|---|---:|---:|
| Existing `serde_json::to_string` | 1,690 | — |
| Pre-size buffer, use serde, checked UTF-8 conversion | 1,446 | −14.4%, 12/12 |
| Pre-size and write fixed JSON fields directly | 446 | −73.7%, 12/12 |

The faster specialized encoder projects to only about **0.13 CPU ms/s** at
this capture's write rate. Test the full writer (including binds and p95 DB
acknowledgment) before duplicating a persisted JSON schema. Also check byte
parity for empty arrays, integer extremes, nulls, both item types and both
lock states.

**SDK callback registry slots.** The generated regional dispatcher already
knows each table's ordinal; it still dispatches with a literal table name and
the SDK hashes that string for `get_mut`. A lookup-only probe generated all
329 literal arms, exercised 341,129 table visits across 124,637 region-14
transactions, and seeded the 23 observed table registrations. Existing
`hashbrown`/`AHasher` lookup took **8.39 ns/visit** versus **0.54 ns** indexing
an optional boxed slot (12/12 pairs lower, same ordered accumulator). This uses
stand-in callback records and excludes real callback execution. Test through
real callbacks with name-based registration/removal resolving to slots once,
absent listeners, older bindings, ordered snapshots, and connection memory.
Do not interpret the lookup-only reduction as SDK CPU saved.

**PostgreSQL:** the live catalogs show `experience_state_entity_id_skill_id`
has the same btree keys, order, collation and opclasses as `experience_state_pkey`.
The nonunique secondary index is 10.9 MiB and is not a constraint or replica
identity. The two independent `inventory(owner_entity_id)` btrees likewise
have the same keys (about 5.7 MiB each). In a 60 s read-only stats interval,
all 28,912 XP updates and 6,217/6,716 inventory updates were HOT, so they
did not update these indexes. Evaluate duplicate-index removal primarily as
storage/maintenance work; a large steady-state CPU win is unlikely. Preserve
the PK and one inventory owner index.

Local isolated probe sources and samples: `/tmp/opencode/live-pocket-probe/`
and `/tmp/opencode/live-ordinal-probe/`. No service, SDK or database schema
changes were made for these measurements.
