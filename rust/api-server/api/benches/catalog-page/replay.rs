//! cargo test -p api --lib compare_catalog_pages -- --ignored --nocapture
use super::*;
use crate::catalog::Catalog;
use crate::inventory::resolution_tests::{cargo_description, item_description};
use std::hint::black_box;
use std::time::Instant;

#[test]
#[ignore = "manual wall-time comparison; excludes SQL and serialization"]
fn compare_catalog_pages() {
    let catalog = Catalog::default();
    let items = (0..5_000)
        .map(|id| {
            let row = item_desc::Model {
                id,
                tier: id % 11 - 1,
                item_list_id: i32::from(id % 9 == 0),
                ..item_description()
            };
            (id, Arc::new(row))
        })
        .collect();
    let cargo = (0..500)
        .map(|id| {
            let row = cargo_desc::Model {
                id,
                tier: id % 11 - 1,
                ..cargo_description()
            };
            (id, Arc::new(row))
        })
        .collect();
    catalog.replace(items, cargo);
    let snapshot = catalog.snapshot();
    let cold = Instant::now();
    black_box(snapshot.listing());
    eprintln!("first listing: {:?}", cold.elapsed());
    for tier in [None, Some(3)] {
        let prepare = |cached| {
            let data = black_box(&snapshot);
            if cached {
                return catalog_page(data, None, tier, None, 25, 25);
            }
            // Previous strategy: filter, clone every match, stable sort, copy page.
            let items = data
                .items
                .values()
                .filter(|r| r.item_list_id <= 0 && tier.is_none_or(|t| t == r.tier))
                .cloned()
                .map(ItemCargo::Item);
            let cargo = data
                .cargo
                .values()
                .filter(|r| tier.is_none_or(|t| t == r.tier))
                .cloned()
                .map(ItemCargo::Cargo);
            let mut rows: Vec<_> = items.chain(cargo).collect();
            rows.sort_by_key(|row| {
                let (late, t, id, _) = row.sort_key();
                (late, t, id)
            });
            (rows[25..50].to_vec(), rows.len() as u64)
        };
        let keys = |(rows, total): (Vec<ItemCargo>, u64)| {
            (
                rows.iter().map(ItemCargo::sort_key).collect::<Vec<_>>(),
                total,
            )
        };
        assert_eq!(keys(prepare(false)), keys(prepare(true)));
        let mut samples = [Vec::new(), Vec::new()];
        for pass in 0..9 {
            for cached in [pass % 2 == 0, pass % 2 != 0] {
                let iterations = if cached { 10_000 } else { 100 };
                let start = Instant::now();
                for _ in 0..iterations {
                    black_box(prepare(cached));
                }
                samples[cached as usize].push(start.elapsed() / iterations);
            }
        }
        let [before, after] = samples.map(|mut times| {
            times.sort_unstable();
            times[4]
        });
        eprintln!("{tier:?}: median/page {before:?} -> {after:?}");
    }
}
