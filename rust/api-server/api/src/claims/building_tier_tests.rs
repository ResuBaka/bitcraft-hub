use super::*;
use entity::building_desc::{BuildingInteractionLevel::All, Function, Model};
use sea_orm::{DbBackend, MockDatabase, Value};
use std::collections::BTreeMap;

fn state(db: MockDatabase) -> AppState {
    let (tx, _) = tokio::sync::mpsc::unbounded_channel();
    AppState::new(db.into_connection(), tx, Default::default())
}

#[tokio::test]
async fn directories_load_grouped_counts_without_full_building_rows() {
    // SeaORM's mock tuple decoder reads the sorted values by position.
    let grouped = |desc: i32, claim: i64, n: i64| {
        BTreeMap::from([
            ("a", Value::from(desc)),
            ("b", claim.into()),
            ("c", n.into()),
        ])
    };
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([vec![
            grouped(10, 100, 4),
            grouped(10, 200, 1),
            grouped(11, 100, 2),
        ]])
        .append_query_results([[BTreeMap::from([
            ("a", Value::from(10_i32)),
            ("b", Value::from(5_i64)),
        ])]])
        .into_connection();
    assert!(building_counts(&db, &[]).await.unwrap().is_empty());
    let counts = building_counts(&db, &[100, 200]).await.unwrap();
    assert_eq!(counts[&10], HashMap::from([(100, 4), (200, 1)]));
    assert_eq!(counts[&11], HashMap::from([(100, 2)]));
    let totals = QueryCore::building_counts_by_desc(&db, vec![10, 12])
        .await
        .unwrap();
    assert_eq!(totals, HashMap::from([(10, 5)]));
    let log = db.into_transaction_log();
    assert_eq!(log.len(), 2);
    for query in &log {
        let sql = &query.statements()[0].sql;
        assert!(sql.contains("COUNT(") && sql.contains("GROUP BY"), "{sql}");
        assert!(!sql.contains("direction_index"));
    }
}

fn building(
    entity_id: i64,
    claim_entity_id: i64,
    building_description_id: i32,
) -> building_state::Model {
    building_state::Model {
        entity_id,
        claim_entity_id,
        building_description_id,
        direction_index: 0,
        constructed_by_player_entity_id: 0,
        region: 1,
    }
}

fn function(
    level: i32,
    crafting_slots: i32,
    refining_slots: i32,
    refining_cargo_slots: i32,
) -> Function {
    Function {
        function_type: 20,
        level,
        crafting_slots,
        refining_slots,
        refining_cargo_slots,
        storage_slots: 0,
        cargo_slots: 0,
        item_slot_size: 0,
        cargo_slot_size: 0,
        trade_orders: 0,
        allowed_item_id_per_slot: vec![],
        concurrent_crafts_per_player: 0,
        terraform: false,
        housing_slots: 0,
        housing_income: 0,
    }
}

fn workshop(functions: Vec<Function>) -> Model {
    Model {
        id: 20,
        functions,
        name: "Workshop".into(),
        icon_asset_name: "workshop_icon".into(),
        description: String::new(),
        rested_buff_duration: 0,
        light_radius: 0,
        model_asset_name: String::new(),
        unenterable: false,
        wilderness: false,
        footprint: vec![],
        max_health: 0,
        ignore_damage: false,
        defense_level: 0,
        decay: 0.,
        maintenance: 0.,
        build_permission: All,
        interact_permission: All,
        has_action: true,
        show_in_compendium: true,
        is_ruins: false,
        not_deconstructible: false,
        destroy_on_unclaim: false,
    }
}

fn row(id: i64, function: Function) -> BTreeMap<&'static str, Value> {
    BTreeMap::from([
        ("id", Value::from(id)),
        ("functions", Value::from(serde_json::json!([function]))),
        ("name", Value::from(format!("Station {id}"))),
        ("icon_asset_name", Value::from(format!("icon_{id}"))),
    ])
}

#[tokio::test]
async fn empty_and_hot_claims_skip_descriptor_queries_and_detail_skips_stations() {
    let state = state(MockDatabase::new(DbBackend::Postgres));
    let (tiers, stations) = building_tiers_by_claim(&state, &[], true).await.unwrap();
    assert!(tiers.is_empty() && stations.is_empty());

    let buildings = [building(1, 100, 20), building(2, 100, 20)];
    state.building_desc.insert(
        20,
        workshop(vec![function(3, 1, 0, 0), function(7, 0, 0, 0)]),
    );
    let (tiers, stations) = building_tiers_by_claim(&state, &buildings, false)
        .await
        .unwrap();
    assert_eq!(tiers[&100], HashSet::from([3, 7]));
    assert!(stations.is_empty());

    state
        .building_desc
        .insert(20, workshop(vec![function(5, 1, 0, 0)]));
    let (tiers, stations) = building_tiers_by_claim(&state, &buildings, true)
        .await
        .unwrap();
    assert_eq!(tiers[&100], HashSet::from([5]));
    assert_eq!(stations[&100][0].count, 2);
    assert_eq!(stations[&100][0].tier, 5);
    assert!(state.conn.clone().into_transaction_log().is_empty());
}

#[tokio::test]
async fn only_distinct_misses_are_batched_and_stations_are_scoped_to_each_claim() {
    let state = state(
        MockDatabase::new(DbBackend::Postgres)
            .append_query_results([[row(10, function(4, 1, 0, 0)), row(30, function(2, 1, 1, 0))]]),
    );
    // Repeated functions count once per mode, at the first qualifying level.
    state.building_desc.insert(
        20,
        workshop(vec![function(4, 1, 0, 0), function(9, 1, 0, 1)]),
    );
    let buildings = [
        building(1, 100, 20),
        building(2, 100, 20),
        building(3, 100, 10),
        building(4, 100, 10),
        building(5, 100, 30),
        building(6, 200, 30),
        building(7, 300, 99),
    ];
    let (tiers, stations) = building_tiers_by_claim(&state, &buildings, true)
        .await
        .unwrap();
    assert_eq!(tiers[&100], HashSet::from([2, 4, 9]));
    assert_eq!(tiers[&200], HashSet::from([2]));
    assert!(!tiers.contains_key(&300));
    assert!(!stations.contains_key(&300));
    assert_eq!(
        stations[&100],
        [
            ClaimStation {
                id: 10,
                function_type: 20,
                tier: 4,
                name: "Station 10".into(),
                icon_asset_name: "icon_10".into(),
                crafting: true,
                passive: false,
                count: 5,
            },
            ClaimStation {
                id: 20,
                function_type: 20,
                tier: 9,
                name: "Workshop".into(),
                icon_asset_name: "workshop_icon".into(),
                crafting: false,
                passive: true,
                count: 3,
            },
        ]
    );
    assert_eq!(stations[&200].len(), 2);
    assert!(stations[&200].iter().all(|s| s.id == 30 && s.count == 1));
    assert_eq!(state.building_desc.len(), 1);
    let log = state.conn.clone().into_transaction_log();
    assert_eq!(log.len(), 1);
    let query = &log[0].statements()[0];
    assert!(query.sql.contains("FROM \"building_desc\""));
    let ids = &query.values.as_ref().unwrap().0;
    assert_eq!(ids.len(), 3);
    for id in [10_i64, 30, 99] {
        assert!(ids.contains(&Value::from(id)));
    }
}

#[tokio::test]
async fn buffered_removal_cannot_repopulate_the_cache_from_a_stale_db_row() {
    let state = state(
        MockDatabase::new(DbBackend::Postgres)
            .append_query_results([vec![row(20, function(3, 1, 0, 0))], vec![]]),
    );
    state
        .building_desc
        .insert(20, workshop(vec![function(5, 1, 0, 0)]));
    state.building_desc.remove(&20);
    let buildings = [building(1, 100, 20)];
    let (tiers, _) = building_tiers_by_claim(&state, &buildings, false)
        .await
        .unwrap();
    assert_eq!(tiers[&100], HashSet::from([3]));
    assert!(!state.building_desc.contains_key(&20));
    let (tiers, _) = building_tiers_by_claim(&state, &buildings, false)
        .await
        .unwrap();
    assert!(tiers.is_empty());
    assert_eq!(state.conn.clone().into_transaction_log().len(), 2);
}
