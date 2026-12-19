use entity::{inventory::ItemStack, shared::Region};
use game_module::module_bindings::TradeOrderState;
use rayon::prelude::*;
use std::{collections::HashSet, sync::Arc};

#[derive(Default)]
pub(crate) struct TradeOrderCache {
    orders: scc::HashMap<i64, Entry>,
}

// Keep a single slot per ID, including across eligibility changes. Travelers
// count toward the cache gauge and API total, but only need regional eviction.
enum Entry {
    Traveler(Region),
    Player(Arc<TradeOrder>),
}

pub(crate) struct TradeOrder {
    pub(crate) region: Region,
    pub(crate) shop_entity_id: i64,
    pub(crate) remaining_stock: i32,
    pub(super) offer_items: Box<[ItemStack]>,
    pub(super) offer_cargo_id: Box<[i32]>,
    pub(crate) required_items: Box<[ItemStack]>,
    pub(super) required_cargo_id: Box<[i32]>,
}

impl Entry {
    fn new(row: TradeOrderState, region: Region) -> Self {
        if row.traveler_trade_order_id.is_some() {
            return Self::Traveler(region);
        }
        Self::Player(Arc::new(TradeOrder {
            region,
            shop_entity_id: row.shop_entity_id as i64,
            remaining_stock: row.remaining_stock,
            offer_items: row.offer_items.into_iter().map(ItemStack::from).collect(),
            offer_cargo_id: row.offer_cargo_id.into_boxed_slice(),
            required_items: row
                .required_items
                .into_iter()
                .map(ItemStack::from)
                .collect(),
            required_cargo_id: row.required_cargo_id.into_boxed_slice(),
        }))
    }

    fn region(&self) -> Region {
        match self {
            Self::Traveler(region) => *region,
            Self::Player(order) => order.region,
        }
    }
}

impl TradeOrderCache {
    pub(crate) fn len(&self) -> usize {
        self.orders.len()
    }

    pub(super) async fn replace_region(&self, region: Region, rows: Vec<TradeOrderState>) {
        // A reconnect snapshot omits orders deleted while disconnected.
        self.orders
            .retain_async(|_, entry| entry.region() != region)
            .await;
        let total = rows.len();
        let travelers: usize = rows
            .into_par_iter()
            .map(|row| {
                let id = row.entity_id as i64;
                let entry = Entry::new(row, region);
                let traveler = matches!(entry, Entry::Traveler(_));
                self.orders.upsert_sync(id, entry);
                usize::from(traveler)
            })
            .sum();
        tracing::debug!(region, total, travelers, "Applied trade order snapshot");
    }

    pub(crate) async fn upsert(&self, region: Region, row: TradeOrderState) {
        self.orders
            .upsert_async(row.entity_id as i64, Entry::new(row, region))
            .await;
    }

    pub(super) async fn remove(&self, id: u64) {
        self.orders.remove_async(&(id as i64)).await;
    }

    /// Visit player orders while counting all distinct IDs in the same scan.
    pub(crate) async fn scan(&self, mut visit: impl FnMut(i64, &Arc<TradeOrder>)) -> u64 {
        // A concurrent SCC resize can revisit an ID.
        let mut seen = HashSet::new();
        self.orders
            .iter_async(|id, entry| {
                if seen.insert(*id)
                    && let Entry::Player(order) = entry
                {
                    visit(*id, order);
                }
                true
            })
            .await;
        seen.len() as u64
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
#[test]
fn compact_layout_including_player_arc_overhead_beats_model() {
    assert!(size_of::<Entry>() <= 16);
    assert!(size_of::<TradeOrder>() <= 80);
    // Compare one occupied slot plus the player's two Arc counters and
    // payload. Both versions also store the map key and slice contents.
    let player = size_of::<Entry>() + 2 * size_of::<usize>() + size_of::<TradeOrder>();
    assert!(player < size_of::<entity::trade_order::Model>());
}
