use super::{AppState, State, StatusCode, TradeOrderCache, get_trade_orders};
use game_module::module_bindings::{ItemStack, ItemType, TradeOrderState};

fn row(entity_id: u64, traveler_trade_order_id: Option<i32>) -> TradeOrderState {
    TradeOrderState {
        entity_id,
        shop_entity_id: u64::MAX - 1,
        remaining_stock: 0,
        offer_items: vec![],
        offer_cargo_id: vec![5, 3, 5],
        required_items: vec![],
        required_cargo_id: vec![7],
        traveler_trade_order_id,
    }
}

#[tokio::test]
async fn reconnect_and_live_changes_keep_one_entry_per_id_including_travelers() {
    let orders = TradeOrderCache::default();
    orders
        .replace_region(1, vec![row(1, None), row(2, Some(0))])
        .await;
    orders
        .replace_region(2, vec![row(3, None), row(4, Some(2))])
        .await;
    assert_eq!(orders.len(), 4);

    orders.replace_region(1, vec![]).await;
    assert_eq!(orders.len(), 2);
    let mut visible = vec![];
    let total = orders
        .scan(|id, order| visible.push((id, order.region)))
        .await;
    assert_eq!(total, 2);
    assert_eq!(visible, [(3, 2)]);

    orders.upsert(2, row(3, Some(0))).await;
    orders.upsert(2, row(3, Some(1))).await;
    assert_eq!(orders.scan(|_, _| panic!("traveler was exposed")).await, 2);
    orders.upsert(2, row(4, None)).await;
    orders.remove(3).await;
    orders.remove(3).await;
    assert_eq!(orders.len(), 1);
    visible.clear();
    assert_eq!(
        orders
            .scan(|id, order| visible.push((id, order.region)))
            .await,
        1
    );
    assert_eq!(visible, [(4, 2)]);
    orders.remove(4).await;
    assert_eq!(orders.len(), 0);
}

#[tokio::test]
async fn response_counts_travelers_but_only_resolves_player_orders() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let conn = sea_orm::MockDatabase::new(sea_orm::DatabaseBackend::Postgres).into_connection();
    let state = AppState::new(conn, tx, Default::default());
    let mut traveler = row(9, Some(0));
    traveler.required_items.push(ItemStack {
        item_id: 999,
        quantity: 1,
        item_type: ItemType::Cargo,
        durability: None,
    });
    let mut player = row(u64::MAX, None);
    player.offer_items.push(ItemStack {
        item_id: 1,
        quantity: 4,
        item_type: ItemType::Item,
        durability: Some(12),
    });
    player.required_items.push(ItemStack {
        item_id: 1,
        quantity: 2,
        item_type: ItemType::Item,
        durability: None,
    });
    state
        .trade_order_state
        .replace_region(7, vec![traveler, player])
        .await;
    assert!(matches!(
        get_trade_orders(State(state.clone())).await,
        Err((StatusCode::SERVICE_UNAVAILABLE, _))
    ));

    state.catalog.upsert_item(entity::item_desc::Model {
        id: 1,
        name: "Item".into(),
        description: String::new(),
        volume: 1,
        durability: 100,
        convert_to_on_durability_zero: 0,
        secondary_knowledge_id: 0,
        model_asset_name: String::new(),
        icon_asset_name: String::new(),
        tier: 1,
        tag: String::new(),
        rarity: entity::shared::JsonRarity::Common,
        compendium_entry: false,
        item_list_id: 0,
    });
    let response = get_trade_orders(State(state)).await.unwrap().0;
    assert_eq!(
        (response.total, response.page, response.per_page),
        (2, 1, 50)
    );
    assert_eq!(response.trade_orders.len(), 1);
    let order = &response.trade_orders[0];
    assert_eq!(
        (order.entity_id, order.shop_entity_id, order.region),
        (-1, -2, 7)
    );
    assert_eq!(order.remaining_stock, 0);
    assert_eq!(order.traveler_trade_order_id, None);
    assert_eq!(order.offer_cargo_id, [5, 3, 5]);
    assert_eq!(order.required_cargo_id, [7]);
    assert_eq!(order.offer_items[0].quantity, 4);
    assert_eq!(order.offer_items[0].durability, Some(12));
    assert_eq!(order.required_items[0].quantity, 2);
    assert_eq!(order.required_items[0].durability, None);
}
