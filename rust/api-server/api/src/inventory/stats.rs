use crate::{AppState, auction_listing_state::scan_orders, trading_orders::TradeOrder};
use axum::{extract::State, http::StatusCode};
use entity::{
    auction_listing_state::AuctionListingState,
    cargo_desc,
    inventory::{InventorySummary, ItemType},
    item_desc,
    shared::Region,
};
use futures::TryStreamExt;
use sea_orm::{DatabaseConnection, DbBackend, DbErr, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use ts_rs::TS;

// Both pocket ownership and barter requests use the same shop classification.
// The game validates trade_orders on the building function, not the building's nickname.
const SHOPS: &str = r#"
    SELECT region, entity_id, true AS trader_stand FROM deployable_state
    WHERE deployable_description_id = 14 -- Trader Stand, not Trader Cart
    UNION ALL
    SELECT b.region, b.entity_id, false AS trader_stand FROM building_state b
    JOIN building_desc d ON d.id = b.building_description_id
    WHERE d.functions::jsonb @? '$[*] ? (@.trade_orders > 0)'
"#;

#[derive(FromQueryResult)]
struct Shop {
    region: Region,
    entity_id: i64,
    trader_stand: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
struct InventoryTradeStats {
    barter_stock: i64,
    market_sell: i64,
    market_coins: i64,
    market_requested: i64,
    // None denotes an unlimited order, not zero or i32::MAX units.
    stand_requested: Option<i64>,
    barter_requested: Option<i64>,
}

impl Default for InventoryTradeStats {
    fn default() -> Self {
        Self {
            barter_stock: 0,
            market_sell: 0,
            market_coins: 0,
            market_requested: 0,
            stand_requested: Some(0),
            barter_requested: Some(0),
        }
    }
}

#[derive(Default)]
struct Bucket {
    normal: i64,
    stand: i64,
    trades: InventoryTradeStats,
}

impl Bucket {
    fn stock(&self) -> i64 {
        self.normal
            + self.stand
            + self.trades.barter_stock
            + self.trades.market_sell
            + self.trades.market_coins
    }
}

type Regions = BTreeMap<Region, Bucket>;
type Quantities = HashMap<(ItemType, i32), Regions>;
type RegionMap<T> = BTreeMap<Region, T>;
// Preserve the existing total, description, region totals and stand stock fields.
type InventoryStat<T> = (
    i64,
    Option<T>,
    RegionMap<i64>,
    RegionMap<i64>,
    RegionMap<InventoryTradeStats>,
);

#[derive(Serialize, Deserialize, TS)]
#[ts(export)]
pub(super) struct AllInventoryStatsResponse {
    items: Vec<InventoryStat<Arc<item_desc::Model>>>,
    cargo: Vec<InventoryStat<Arc<cargo_desc::Model>>>,
}

fn bucket(all: &mut Quantities, kind: ItemType, id: i32, region: Region) -> &mut Bucket {
    all.entry((kind, id))
        .or_default()
        .entry(region)
        .or_default()
}

fn record_market(all: &mut Quantities, order: &AuctionListingState, buy: bool) {
    let kind = match order.item_type {
        0 => ItemType::Item,
        1 => ItemType::Cargo,
        _ => return,
    };
    if order.quantity <= 0 {
        return;
    }
    let trades = &mut bucket(all, kind, order.item_id, order.region).trades;
    if buy {
        trades.market_requested += i64::from(order.quantity);
        if order.stored_coins > 0 {
            const HEX_COINS: i32 = 1;
            bucket(all, ItemType::Item, HEX_COINS, order.region)
                .trades
                .market_coins += i64::from(order.stored_coins);
        }
    } else {
        trades.market_sell += i64::from(order.quantity);
    }
}

fn record_barter(all: &mut Quantities, order: &TradeOrder, trader_stand: bool) {
    if order.remaining_stock <= 0 {
        return;
    }
    for stack in &order.required_items {
        if stack.quantity <= 0 {
            continue;
        }
        let trades = &mut bucket(all, stack.item_type.clone(), stack.item_id, order.region).trades;
        let requested = if trader_stand {
            &mut trades.stand_requested
        } else {
            &mut trades.barter_requested
        };
        if order.remaining_stock == i32::MAX {
            *requested = None;
        } else if let Some(quantity) = requested {
            *quantity += i64::from(stack.quantity) * i64::from(order.remaining_stock);
        }
    }
}

async fn pocket_stock(db: &DatabaseConnection) -> Result<Quantities, DbErr> {
    let sql = format!(
        r#"
        WITH shops AS ({SHOPS})
        SELECT SUM((content->>'quantity')::bigint)::bigint AS total_quantity,
               (content->>'item_id')::integer AS item_id, content->'item_type' AS item_type,
               region, trader_stand
        FROM (
            SELECT i.region, s.trader_stand, jsonb_path_query(i.pockets, '$[*].contents ? (@ != null)') AS content
            FROM inventory i LEFT JOIN shops s ON s.region = i.region AND s.entity_id = i.owner_entity_id
        ) pockets
        GROUP BY item_id, item_type, region, trader_stand
    "#
    );
    let mut rows =
        InventorySummary::find_by_statement(Statement::from_string(DbBackend::Postgres, sql))
            .stream(db)
            .await?;
    let mut all = Quantities::new();
    while let Some(row) = rows.try_next().await? {
        let counts = bucket(&mut all, row.item_type, row.item_id, row.region);
        match row.trader_stand {
            None => counts.normal += row.total_quantity,
            Some(true) => counts.stand += row.total_quantity,
            Some(false) => counts.trades.barter_stock += row.total_quantity,
        }
    }
    Ok(all)
}

fn summarize<T>(regions: Regions, desc: Option<T>) -> InventoryStat<T> {
    let mut entry = (
        0,
        desc,
        RegionMap::new(),
        RegionMap::new(),
        RegionMap::new(),
    );
    for (region, counts) in regions {
        let stock = counts.stock();
        entry.0 += stock;
        entry.2.insert(region, stock); // Include regions with demand but no stock.
        if counts.stand != 0 {
            entry.3.insert(region, counts.stand);
        }
        if counts.trades != InventoryTradeStats::default() {
            entry.4.insert(region, counts.trades);
        }
    }
    entry
}

async fn collect(state: &AppState) -> Result<AllInventoryStatsResponse, DbErr> {
    let mut all = pocket_stock(&state.conn).await?;
    let shops: HashMap<_, _> =
        Shop::find_by_statement(Statement::from_string(DbBackend::Postgres, SHOPS))
            .all(&state.conn)
            .await?
            .into_iter()
            .map(|s| ((s.region, s.entity_id), s.trader_stand))
            .collect();
    state
        .trade_order_state
        .scan(|_, order| {
            if let Some(&stand) = shops.get(&(order.region, order.shop_entity_id)) {
                record_barter(&mut all, order, stand);
            }
        })
        .await;
    for (orders, buy) in [
        (&state.sell_order_state, false),
        (&state.buy_order_state, true),
    ] {
        scan_orders(orders, None, |order| record_market(&mut all, order, buy)).await;
    }
    let mut items = Vec::new();
    let mut cargo = Vec::new();
    let descriptions = state.catalog.snapshot();
    for ((kind, id), regions) in all {
        match kind {
            ItemType::Item => items.push(summarize(regions, descriptions.items.get(&id).cloned())),
            ItemType::Cargo => cargo.push(summarize(regions, descriptions.cargo.get(&id).cloned())),
        }
    }
    items.sort_by_key(|v| std::cmp::Reverse(v.0));
    cargo.sort_by_key(|v| std::cmp::Reverse(v.0));
    Ok(AllInventoryStatsResponse { items, cargo })
}

pub(super) async fn all_inventory_stats(
    State(state): State<AppState>,
) -> Result<axum_codec::Codec<AllInventoryStatsResponse>, (StatusCode, &'static str)> {
    collect(&state)
        .await
        .map(axum_codec::Codec)
        .map_err(|error| {
            tracing::error!(%error, "Could not read inventory trade stats");
            (StatusCode::INTERNAL_SERVER_ERROR, "Unexpected error")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use game_module::module_bindings::{ItemStack, ItemType as GameItemType, TradeOrderState};

    #[test]
    fn market_reserves_are_stock_in_their_own_item_and_region() {
        let mut all = Quantities::new();
        let mut order = AuctionListingState {
            entity_id: 10,
            owner_entity_id: 20,
            claim_entity_id: 30,
            item_id: 1,
            item_type: 1,
            quantity: 6,
            price_threshold: 10,
            stored_coins: 60,
            timestamp: entity::shared::timestamp::Timestamp {
                __timestamp_micros_since_unix_epoch__: chrono::DateTime::UNIX_EPOCH,
            },
            region: 2,
        };
        record_market(&mut all, &order, true);
        order.region = 3;
        order.quantity = 4;
        record_market(&mut all, &order, false);
        let cargo = summarize(all.remove(&(ItemType::Cargo, 1)).unwrap(), Some(()));
        assert_eq!(cargo.0, 4);
        assert_eq!(cargo.2, BTreeMap::from([(2, 0), (3, 4)]));
        assert_eq!(cargo.4[&2].market_requested, 6);
        assert_eq!(cargo.4[&3].market_sell, 4);
        let coins = summarize(all.remove(&(ItemType::Item, 1)).unwrap(), Some(()));
        assert_eq!((coins.0, coins.4[&2].market_coins), (60, 60));
    }

    #[tokio::test]
    async fn barter_counts_required_units_but_never_adds_offers_or_demand_to_stock() {
        let stack = ItemStack {
            item_type: GameItemType::Cargo,
            item_id: 8,
            quantity: 3,
            durability: None,
        };
        let orders = crate::trading_orders::TradeOrderCache::default();
        for (entity_id, shop_entity_id, remaining_stock, traveler_trade_order_id) in [
            (1, 2, 4, None),
            (2, 3, i32::MAX, None),
            (3, 2, i32::MAX, Some(1)),
            (4, 2, 0, None),
        ] {
            orders
                .upsert(
                    3,
                    TradeOrderState {
                        entity_id,
                        shop_entity_id,
                        remaining_stock,
                        offer_items: vec![stack.clone()],
                        required_items: vec![stack.clone()],
                        offer_cargo_id: vec![],
                        required_cargo_id: vec![],
                        traveler_trade_order_id,
                    },
                )
                .await;
        }
        let mut all = Quantities::new();
        let counts = bucket(&mut all, ItemType::Cargo, 8, 3);
        counts.normal = 9;
        counts.stand = 1;
        counts.trades.barter_stock = 2;
        orders
            .scan(|_, order| record_barter(&mut all, order, order.shop_entity_id == 3))
            .await;
        let row = summarize(all.remove(&(ItemType::Cargo, 8)).unwrap(), Some(()));
        assert_eq!(
            (row.0, row.2[&3], row.3[&3], row.4[&3].barter_stock),
            (12, 12, 1, 2)
        );
        assert_eq!(row.4[&3].barter_requested, Some(12));
        assert_eq!(row.4[&3].stand_requested, None);
    }
}
