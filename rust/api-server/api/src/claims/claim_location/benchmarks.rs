//! Ignored profiling tests for the claim-location index. Run one at a time:
//!
//! ```sh
//! cargo test -p api --lib claims::claim_location::benchmarks -- --ignored --nocapture
//! ```
//!
//! `profile_claim_index_retained_heap` prints the index's retained heap
//! (sorted arrays + claim dictionary) and bytes per tile. The latency tests
//! print per-operation nanoseconds. Raw outputs are saved per implementation
//! under `/tmp/opencode/claim-location-compact-2026-11-22/`.

use super::{ClaimAtLocation, MAX_TILE_EDITS, OverworldTile, SortedOverworld, TileRow};
use std::hint::black_box;
use std::time::Instant;

const BENCH_TILES: usize = 3_291_000;
const BENCH_EDITS: usize = 4_096;

impl super::ClaimLocationSubscriptions {
    pub(crate) fn disable_search_hints_for_replay(&self, region: entity::shared::Region) {
        self.update(region, |state| {
            let super::Overworld::Ready(index) = &mut state.overworld else {
                panic!("replay needs a ready claim index")
            };
            assert!(!index.base.search_hints.is_empty());
            index.base.search_hints = Box::default();
        });
    }
}

/// Deterministic xorshift so baseline and instrumented runs build identical data.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn generate_rows(count: usize) -> (Vec<TileRow>, Vec<u64>) {
    let mut rng = Rng::new(0x9E37_79B9_7F4A_7C15);
    let mut rows = Vec::with_capacity(count);
    let mut ids = Vec::with_capacity(count);
    const CLAIMS_PER_TILE: u64 = 32;
    for i in 0..count as u64 {
        // Unique pseudo-random IDs over the full u64 range.
        let id = i.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        // One claim covers ~CLAIMS_PER_TILE tiles; claim IDs repeat.
        let claim = (i / CLAIMS_PER_TILE)
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let x = ((rng.next_u64() >> 32) % 2048) as i32 - 1024;
        let z = ((rng.next_u64() >> 48) % 2048) as i32 - 1024;
        rows.push(TileRow {
            id,
            tile: OverworldTile {
                claim,
                coords: (x, z),
            },
        });
        ids.push(id);
    }
    (rows, ids)
}

fn claim_value(result: ClaimAtLocation) -> u64 {
    match result {
        ClaimAtLocation::Claim(claim) => claim,
        ClaimAtLocation::Unclaimed => 0,
        ClaimAtLocation::Unknown => 1,
    }
}

fn read_vm_hwm_kb() -> Option<u64> {
    std::fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find(|line| line.starts_with("VmHWM"))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
}

#[test]
#[ignore = "profile: regional claim cache, lookups, edits and rebuild"]
fn profile_regional_cache() {
    let (mut rows, _) = generate_rows(365_667);
    for (i, row) in rows.iter_mut().enumerate() {
        row.id = u64::from((i as u32).wrapping_mul(0x9e37_79b9));
        row.tile.claim = (i / 800) as u64;
    }
    let begin = Instant::now();
    let mut index = SortedOverworld::new(rows.clone());
    let build = begin.elapsed();
    let bytes = index.bytes();
    let begin = Instant::now();
    let mut hash = 0u64;
    for row in rows.iter().cycle().take(2_000_000) {
        let value = claim_value(index.lookup(row.tile.coords));
        hash = hash.wrapping_mul(31).wrapping_add(value);
    }
    let lookup = begin.elapsed();
    let begin = Instant::now();
    for row in rows.iter().take(4000) {
        let previous = index.get(row.id);
        assert!(previous == Some(row.tile));
        let mut next = row.tile;
        next.coords.0 += 1;
        index.replace(row.id, previous, Some(next));
    }
    let edits = begin.elapsed();
    let begin = Instant::now();
    index.rebuild();
    let rebuild = begin.elapsed();
    for (i, row) in rows.iter().enumerate() {
        let mut expected = row.tile;
        expected.coords.0 += i32::from(i < 4000);
        assert!(index.get(row.id) == Some(expected));
    }
    eprintln!(
        "bytes={bytes} build_ms={:.3} lookup_ns={:.2} edit_ns={:.1} rebuild_ms={:.3} digest={hash:x}",
        build.as_secs_f64() * 1e3,
        lookup.as_nanos() as f64 / 2_000_000.,
        edits.as_nanos() as f64 / 4000.,
        rebuild.as_secs_f64() * 1e3,
    );
}

#[test]
#[ignore = "profile: claim index — retained heap and latency"]
fn profile_claim_index_retained_heap() {
    let (rows, _ids) = generate_rows(BENCH_TILES);
    let index = SortedOverworld::new(rows);
    let rows = index.rows();
    let bytes = index.bytes();
    eprintln!(
        "tiles={rows} retained_bytes={bytes} bytes_per_tile={:.2}",
        bytes as f64 / rows as f64
    );
}

#[test]
#[ignore = "profile: claim index — lookup latency (hits and misses)"]
fn profile_claim_index_lookup_latency() {
    let (rows, _ids) = generate_rows(BENCH_TILES);
    let hits: Vec<(i32, i32)> = rows.iter().map(|row| row.tile.coords).collect();
    let index = SortedOverworld::new(rows);

    // Warm one pass so page faults are not part of the measured path.
    let mut sum = 0u64;
    for &coord in hits.iter().take(1_000_000) {
        sum ^= claim_value(index.lookup(coord));
    }
    black_box(sum);

    const ITERS: usize = 4_000_000;
    let mut sum = 0u64;
    let start = Instant::now();
    for i in 0..ITERS {
        sum ^= claim_value(index.lookup(hits[i % hits.len()]));
    }
    black_box(sum);
    let hit_ns = start.elapsed().as_nanos() as f64 / ITERS as f64;

    let mut sum = 0u64;
    let start = Instant::now();
    for i in 0..ITERS {
        let coord = (hits[i % hits.len()].0 + 4096, hits[i % hits.len()].1);
        sum ^= claim_value(index.lookup(coord));
    }
    black_box(sum);
    let miss_ns = start.elapsed().as_nanos() as f64 / ITERS as f64;

    eprintln!("hit_ns_per_lookup={hit_ns:.1} miss_ns_per_lookup={miss_ns:.1}");
}

#[test]
#[ignore = "profile: claim index — edit latency"]
fn profile_claim_index_edit_latency() {
    let (rows, ids) = generate_rows(BENCH_TILES);
    let mut index = SortedOverworld::new(rows);
    let mut rng = Rng::new(987_654_321);
    let start = Instant::now();
    for i in 0..BENCH_EDITS {
        let id = ids[(rng.next_u64() as usize) % ids.len()];
        let Some(previous) = index.get(id) else {
            continue;
        };
        let wide = i % 2 == 0;
        let next = OverworldTile {
            claim: previous.claim,
            coords: if wide {
                (previous.coords.0.wrapping_add(300_000), previous.coords.1)
            } else {
                (previous.coords.0.wrapping_add(1), previous.coords.1)
            },
        };
        index.replace(id, Some(previous), Some(next));
        black_box(&index);
    }
    let edit_ns = start.elapsed().as_nanos() as f64 / BENCH_EDITS as f64;
    eprintln!("edit_ns_per_replace={edit_ns:.1}");
}

#[test]
#[ignore = "profile: claim index — rebuild time and retained heap"]
fn profile_claim_index_rebuild() {
    let (rows, ids) = generate_rows(BENCH_TILES);
    let mut index = SortedOverworld::new(rows);
    let before = index.bytes();
    let mut rng = Rng::new(987_654_321);
    for _ in 0..MAX_TILE_EDITS {
        let id = ids[(rng.next_u64() as usize) % ids.len()];
        let Some(previous) = index.get(id) else {
            continue;
        };
        let next = OverworldTile {
            claim: previous.claim,
            coords: (previous.coords.0.wrapping_add(1), previous.coords.1),
        };
        index.replace(id, Some(previous), Some(next));
    }
    let start = Instant::now();
    index.rebuild();
    let rebuild_ms = start.elapsed().as_millis();
    let after = index.bytes();
    eprintln!("rebuild_ms={rebuild_ms} retained_before={before} retained_after={after}");
}

#[test]
#[ignore = "profile: claim index — rebuild under heaptrack"]
fn profile_claim_index_rebuild_heaptrack() {
    let (rows, ids) = generate_rows(BENCH_TILES);
    let mut index = SortedOverworld::new(rows);
    eprintln!("MARKER: retained_before_rebuild bytes={}", index.bytes());
    let mut rng = Rng::new(987_654_321);
    for _ in 0..MAX_TILE_EDITS {
        let id = ids[(rng.next_u64() as usize) % ids.len()];
        let Some(previous) = index.get(id) else {
            continue;
        };
        let next = OverworldTile {
            claim: previous.claim,
            coords: (previous.coords.0.wrapping_add(1), previous.coords.1),
        };
        index.replace(id, Some(previous), Some(next));
    }
    eprintln!(
        "MARKER: before_rebuild edits={} dirty_coords={} VmHWM_kb={:?}",
        index.edits.len(),
        index.dirty_coords.len(),
        read_vm_hwm_kb()
    );
    let start = Instant::now();
    index.rebuild();
    eprintln!(
        "MARKER: after_rebuild bytes={} elapsed_ms={} VmHWM_kb={:?}",
        index.bytes(),
        start.elapsed().as_millis(),
        read_vm_hwm_kb()
    );
    black_box(&index);
}

#[test]
#[ignore = "profile: both initial callback orders including unrelated locations"]
fn profile_claim_index_initial_join() {
    use game_module::module_bindings::{ClaimTileState, LocationState};

    for (count, unrelated, relative) in [
        (365_667, 365_667, true),
        (365_667, 365_667, false),
        (30_000, 1_500_000, false),
    ] {
        let id = |i: usize| {
            if relative {
                // Permute within a u32 span crossing a high-byte boundary.
                0xfeff_ffff_8123_4567 + u64::from((i as u32).wrapping_mul(0x9e37_79b9))
            } else {
                (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            }
        };
        let claims: Vec<_> = (0..count)
            .map(|i| ClaimTileState {
                entity_id: id(i),
                claim_id: (i / 800) as u64,
            })
            .collect();
        let mut locations: Vec<_> = (0..count + unrelated)
            .map(|i| LocationState {
                entity_id: id(i),
                chunk_index: 0,
                dimension: 1,
                x: (i / 1000) as i32,
                z: (i % 1000) as i32,
            })
            .collect();
        let mut rng = Rng::new(987_654_321);
        for i in (1..locations.len()).rev() {
            locations.swap(i, rng.next_u64() as usize % (i + 1));
        }

        for claims_first in [true, false] {
            let index = super::ClaimLocationSubscriptions::default();
            index.reset(1);
            let start = Instant::now();
            if claims_first {
                index.claims_initial(1, &claims);
                index.locations_initial(1, &locations);
            } else {
                index.locations_initial(1, &locations);
                index.claims_initial(1, &claims);
            }
            index.finish_initial(1);
            let elapsed = start.elapsed();
            index.update(1, |state| {
                let super::Overworld::Ready(index) = &state.overworld else {
                    panic!("join did not publish");
                };
                assert_eq!(index.rows(), count);
                eprintln!(
                    "claims={count} unrelated={unrelated} relative={relative} claims_first={claims_first} elapsed={elapsed:?} retained_bytes={}",
                    index.bytes()
                );
                for (i, row) in claims.iter().enumerate().step_by(101) {
                    let tile = index.get(row.entity_id).unwrap();
                    assert_eq!(tile.claim, row.claim_id);
                    assert_eq!(tile.coords, ((i / 1000) as i32, (i % 1000) as i32));
                }
            });
        }
    }
}
