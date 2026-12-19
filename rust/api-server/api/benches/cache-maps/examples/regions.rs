//! Model PlayerEquipment: each worker updates players in its own region.
//! Distinct region IDs can still contend on the outer map's lock.
use std::collections::HashMap;
use std::sync::Barrier;
use std::thread;
use std::time::Instant;

const REGIONS: i16 = 4;
const PLAYERS: u64 = 256;
const UPDATES: u64 = 500_000;
type Players = HashMap<u64, u64>;

fn players() -> Players {
    (0..PLAYERS).map(|id| (id, 0)).collect()
}

fn measure(update: impl Fn(i16, u64) + Sync) -> f64 {
    let start = Barrier::new(REGIONS as usize);
    thread::scope(|scope| {
        let workers: Vec<_> = (1..=REGIONS)
            .map(|region| {
                let (start, update) = (&start, &update);
                scope.spawn(move || {
                    start.wait();
                    let begin = Instant::now();
                    for i in 0..UPDATES {
                        update(region, i % PLAYERS);
                    }
                    begin.elapsed()
                })
            })
            .collect();
        let slowest = workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .max()
            .unwrap();
        slowest.as_secs_f64() * 1e3
    })
}

fn dashmap() -> f64 {
    let regions = dashmap::DashMap::new();
    for region in 1..=REGIONS {
        regions.insert(region, players());
    }
    let ms = measure(|region, id| {
        *regions.get_mut(&region).unwrap().get_mut(&id).unwrap() += 1;
    });
    for region in 1..=REGIONS {
        assert_eq!(regions.get(&region).unwrap().values().sum::<u64>(), UPDATES);
    }
    ms
}

fn scc(regions: scc::HashMap<i16, Players>) -> f64 {
    for region in 1..=REGIONS {
        regions.upsert_sync(region, players());
    }
    let ms = measure(|region, id| {
        regions
            .update_sync(&region, |_, players| *players.get_mut(&id).unwrap() += 1)
            .unwrap();
    });
    for region in 1..=REGIONS {
        let total = regions.read_sync(&region, |_, players| players.values().sum::<u64>());
        assert_eq!(total, Some(UPDATES));
    }
    ms
}

fn main() {
    // Rotate the order across runs; each sample uses fresh maps and hashes.
    for run in 0..9 {
        for offset in 0..3 {
            let (name, ms) = match (run + offset) % 3 {
                0 => ("dashmap", dashmap()),
                1 => ("scc-map", scc(scc::HashMap::new())),
                _ => ("scc-map-4096", scc(scc::HashMap::with_capacity(4096))),
            };
            println!("run={run} backend={name} slowest_writer_ms={ms:.2}");
        }
    }
}
