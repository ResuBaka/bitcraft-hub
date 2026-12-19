//! Offline equipment microbenchmarks; only counts, timings and digests leave the process.
use super::*;
use game_module::module_bindings::{EquipmentDesc, ItemDesc, PlayerState};
use spacetimedb_sdk::{
    __codegen::{__sats::bsatn, __ws::v2::ServerMessage},
    unstable::streaming_decompression::streaming,
};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::{hint::black_box, sync::Barrier, thread, time::Instant};

const REGIONS: Region = 4;
const WRITES: usize = 200_000;
const READS: usize = 200_000;
const REQUESTS: usize = 8_000;

fn input(state: &AppState) -> (Vec<EquipmentState>, Vec<EquipmentDesc>) {
    let bytes = std::fs::read(std::env::var_os("EQUIPMENT_WIRE").unwrap()).unwrap();
    let mut frames = &bytes[..];
    let mut equipment = Vec::new();
    let mut stats = Vec::new();
    let mut items = crate::catalog::Rows::new();
    while !frames.is_empty() {
        let n = u64::from_le_bytes(frames[1..9].try_into().unwrap()) as usize;
        let (payload, rest) = frames[9..].split_at(n);
        frames = rest;
        let ServerMessage::SubscribeApplied(sub) = streaming(payload).unwrap() else {
            continue;
        };
        for table in sub.rows.tables {
            let rows = table.rows.iter_slices();
            match &table.table[..] {
                "equipment_state" => {
                    equipment.extend(rows.map(|r| bsatn::from_slice::<EquipmentState>(r).unwrap()))
                }
                "equipment_desc" => {
                    stats.extend(rows.map(|r| bsatn::from_slice::<EquipmentDesc>(r).unwrap()))
                }
                "player_state" => {
                    for r in rows {
                        let row = bsatn::from_slice::<PlayerState>(r).unwrap();
                        let model = entity::player_state::ModelBuilder::new(row)
                            .with_region(1)
                            .build();
                        state.player_state.insert(model.entity_id, model);
                    }
                }
                "item_desc" => {
                    for r in rows {
                        let row = bsatn::from_slice::<ItemDesc>(r)
                            .or_else(|_| {
                                // Older captures predate the final marketplace restriction flag.
                                bsatn::from_slice::<ItemDesc>(&[r, &[0]].concat())
                            })
                            .unwrap();
                        items.insert(row.id, std::sync::Arc::new(row.into()));
                    }
                }
                _ => {}
            }
        }
        if !equipment.is_empty()
            && !stats.is_empty()
            && !items.is_empty()
            && !state.player_state.is_empty()
        {
            break;
        }
    }
    assert!(!equipment.is_empty() && !stats.is_empty() && !items.is_empty());
    state.catalog.replace_items(items);
    (equipment, stats)
}

#[tokio::test]
#[ignore = "private region-14 fixture; set EQUIPMENT_WIRE"]
async fn equipment_cache_replay() {
    let (tx, _) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Default::default(), tx, Default::default());
    let (rows, stats) = input(&state);
    let cache = &state.player_equipment;
    let load_stats = || {
        cache.begin_global_metadata();
        for row in &stats {
            cache.global_item_stats(row.item_id, Some(row.stats.clone()));
        }
        cache.finish_global_metadata();
    };
    load_stats();
    let writers: Vec<_> = (1..=REGIONS)
        .map(|region| {
            let writer = cache.reset(region);
            for row in &rows {
                writer.upsert(row);
            }
            cache.ready(region);
            writer
        })
        .collect();
    let ids: Vec<_> = rows
        .iter()
        .filter(|row| {
            row.equipment_slots.iter().any(|slot| slot.item.is_some())
                && state.player_state.contains_key(&(row.entity_id as i64))
        })
        .map(|row| row.entity_id)
        .collect();
    assert!(!ids.is_empty());
    let mut digest = DefaultHasher::new();
    let mut equipped = 0;
    let mut bonuses = 0;
    for &id in &ids {
        let response = player_equipment(State(state.clone()), Path(id as i64))
            .await
            .unwrap();
        for item in response.0.slots.iter().filter_map(|s| s.item.as_ref()) {
            equipped += 1;
            bonuses += item.stats.as_ref().map_or(0, |v| v.len());
        }
        serde_json::to_vec(&response.0).unwrap().hash(&mut digest);
        response.to_msgpack().unwrap().hash(&mut digest);
    }
    assert!(bonuses > 0);
    println!(
        "rows={} stats={} profiles={} equipped={equipped} bonuses={bonuses} digest={:016x}",
        rows.len(),
        stats.len(),
        ids.len(),
        digest.finish()
    );
    let slots: Vec<_> = ids
        .iter()
        .map(|&id| cache.snapshot(1, id).unwrap().slots)
        .collect();
    let descriptions = state.catalog.snapshot();

    for pass in 0..6 {
        let start = Instant::now();
        for _ in 0..50 {
            load_stats();
        }
        let load = start.elapsed().as_secs_f64() * 1e6 / 50.;

        let start = Instant::now();
        for i in 0..READS {
            black_box(cache.snapshot(1, ids[i % ids.len()]).unwrap());
        }
        let read = start.elapsed().as_secs_f64() * 1e9 / READS as f64;

        let start = Instant::now();
        for i in 0..REQUESTS {
            black_box(resolve_slots(
                &cache.stats_snapshot(),
                &descriptions,
                &slots[i % slots.len()],
            ));
        }
        let resolve = start.elapsed().as_secs_f64() * 1e9 / REQUESTS as f64;

        let start = Instant::now();
        for i in 0..REQUESTS {
            black_box(
                player_equipment(State(state.clone()), Path(ids[i % ids.len()] as i64))
                    .await
                    .unwrap(),
            );
        }
        let request = start.elapsed().as_secs_f64() * 1e9 / REQUESTS as f64;

        let writes = |count: Region| {
            let start = Barrier::new(count as usize);
            thread::scope(|scope| {
                let jobs: Vec<_> = (1..=count)
                    .map(|region| {
                        let (rows, start) = (&rows, &start);
                        let writer = &writers[region as usize - 1];
                        scope.spawn(move || {
                            start.wait();
                            let begin = Instant::now();
                            for i in 0..WRITES {
                                writer.upsert(&rows[i % rows.len()]);
                            }
                            begin.elapsed()
                        })
                    })
                    .collect();
                jobs.into_iter()
                    .map(|job| job.join().unwrap())
                    .max()
                    .unwrap()
                    .as_secs_f64()
                    * 1e9
                    / WRITES as f64
            })
        };
        let single = writes(1);
        let four = writes(REGIONS);
        println!(
            "pass={pass} load_us={load:.2} read_ns={read:.2} resolve_ns={resolve:.2} request_ns={request:.2} single_ns={single:.2} four_ns={four:.2}"
        );
    }
}
