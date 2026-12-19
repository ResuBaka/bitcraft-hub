use super::*;
use axum::extract::{Path, State};
use entity::inventory::{ItemStack, Pocket};
use sea_orm::{DbBackend, MockDatabase};

fn state(db: DbConn) -> AppState {
    let (tx, _) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(db, tx, Default::default());
    for (id, tier) in [(1, 1), (2, 1), (3, 2)] {
        state.catalog.upsert_item(entity::item_desc::Model {
            id,
            name: format!("Item {id}"),
            description: String::new(),
            volume: 1,
            durability: 100,
            convert_to_on_durability_zero: 0,
            secondary_knowledge_id: 0,
            model_asset_name: String::new(),
            icon_asset_name: String::new(),
            tier,
            tag: String::new(),
            rarity: entity::shared::JsonRarity::Common,
            compendium_entry: false,
            item_list_id: 0,
        });
    }
    state
}

fn pocket(item_id: i32, quantity: i32, durability: i32) -> Pocket {
    Pocket {
        volume: 20,
        locked: true,
        contents: Some(ItemStack {
            item_id,
            quantity,
            item_type: ItemType::Item,
            durability: Some(durability),
        }),
    }
}

fn row(
    entity_id: i64,
    owner_entity_id: i64,
    inventory_index: i32,
    pockets: Vec<Pocket>,
) -> inventory::Model {
    inventory::Model {
        entity_id,
        owner_entity_id,
        player_owner_entity_id: 55,
        inventory_index,
        cargo_index: 3,
        pockets,
        region: 12,
    }
}

#[tokio::test]
async fn claim_reads_all_members_once_even_without_cached_players() {
    // All queries return empty results; only the inventory query count matters.
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results(vec![Vec::<inventory::Model>::new(); 16])
        .into_connection();
    let state = state(db.clone());
    state.claim_state.insert(
        10,
        entity::claim_state::Model {
            entity_id: 10,
            owner_player_entity_id: 1,
            owner_building_entity_id: 0,
            name: "Test".into(),
            neutral: false,
            region: 12,
        },
    );
    for id in 1..=4 {
        state.add_claim_member(entity::claim_member_state::Model {
            entity_id: id,
            player_entity_id: id,
            claim_entity_id: 10,
            user_name: format!("Member {id}"),
            inventory_permission: false,
            build_permission: false,
            officer_permission: false,
            co_owner_permission: false,
            region: 12,
        });
    }

    let claim = super::super::get_claim(State(state), Path(10))
        .await
        .unwrap()
        .0;
    assert_eq!(claim.members.len(), 4);
    for key in ["players", "players_offline"] {
        assert!(claim.inventorys[key].is_empty());
        assert!(claim.tool_inventorys[key].is_empty());
        assert!(claim.traveler_tasks[key].is_empty());
    }
    assert!(claim.inventorys["buildings"].is_empty());
    assert!(!claim.tool_inventorys.contains_key("buildings"));

    let log = db.into_transaction_log();
    let reads: Vec<_> = log
        .iter()
        .flat_map(|tx| tx.statements())
        .filter(|stmt| stmt.sql.contains("FROM \"inventory\""))
        .collect();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].values.as_ref().unwrap().0.len(), 4);
}

#[tokio::test]
async fn displays_lowest_belt_but_counts_all_belts_only_for_cached_players() {
    let state = state(Default::default());
    let mut members = (1..=4)
        .map(|id| {
            (
                id,
                ClaimDescriptionStateMember {
                    entity_id: id,
                    user_name: format!("Member {id}"),
                    inventory_permission: false,
                    build_permission: false,
                    officer_permission: false,
                    co_owner_permission: false,
                    online_state: if id == 1 {
                        OnlineState::Online
                    } else {
                        OnlineState::Offline
                    },
                    skills_ranks: None,
                    inventory: None,
                },
            )
        })
        .collect();
    let rows = [
        row(90, 1, 1, vec![pocket(1, 2, 50)]),
        row(91, 2, 1, vec![]),
        row(12, 1, 1, vec![pocket(1, 3, 70), pocket(99, 1, 30)]),
        row(13, 1, 2, vec![pocket(1, 8, 20)]),
        row(14, 3, 0, vec![pocket(1, 7, 10)]),
        row(15, 4, 1, vec![pocket(1, 9, 40)]),
        row(16, 4, 0, vec![pocket(1, 9, 40)]),
    ];
    let task = |id, completed| traveler_task_state::Model {
        entity_id: id,
        player_entity_id: id,
        task_id: 7,
        traveler_id: 2,
        completed,
        region: 12,
    };
    let [(key, online), (offline_key, offline)] = member_groups(
        &state.catalog.snapshot(),
        &mut members,
        &HashSet::from([1, 2, 3]),
        &rows,
        &[task(1, true), task(2, false)],
    );
    let belt = members[&1].inventory.as_ref().unwrap();
    assert_eq!((belt.entity_id, belt.region, belt.cargo_index), (12, 12, 3));
    assert_eq!(
        belt.pockets[0].contents.as_ref().unwrap().durability,
        Some(70)
    );
    assert!(belt.pockets[1].locked && belt.pockets[1].contents.is_none());
    assert!(members[&2].inventory.as_ref().unwrap().pockets.is_empty());
    assert!(members[&3].inventory.is_none());
    assert_eq!(members[&4].inventory.as_ref().unwrap().entity_id, 15);

    assert_eq!((key, offline_key), ("players", "players_offline"));
    assert!(online.tasks[&7].is_empty());
    assert_eq!(offline.tasks[&7], [2]);
    assert_eq!(online.standard.finish().0[0].quantity, 8);
    assert_eq!(offline.standard.finish().0[0].quantity, 7);
    assert!(offline.tools.finish().0.is_empty());
    let (tools, locations) = online.tools.finish();
    assert_eq!(tools.len(), 1);
    assert_eq!((tools[0].quantity, tools[0].durability), (5, Some(50)));
    assert_eq!(locations[0].durability, Some(50));
    assert_eq!(
        locations[0].locations[0].owner_name.as_deref(),
        Some("Member 1")
    );
}

#[tokio::test]
async fn building_pockets_merge_per_inventory_and_sort_by_tier_then_quantity() {
    let state = state(Default::default());
    let mut group = InventoryGroup::default();
    for row in [
        row(
            8,
            10,
            1,
            vec![pocket(1, 2, 80), pocket(2, 5, 20), pocket(1, 1, 30)],
        ),
        row(9, 10, 0, vec![pocket(1, 4, 10), pocket(3, 1, 20)]),
    ] {
        group.add(
            &state.catalog.snapshot(),
            &row,
            Owner::Building(6, Some("Depot")),
        );
    }
    let (totals, locations) = group.finish();
    let sorted: Vec<_> = totals
        .iter()
        .map(|item| (item.item_id, item.quantity))
        .collect();
    assert_eq!(sorted, [(3, 1), (1, 7), (2, 5)]);
    let item = locations.iter().find(|item| item.item_id == 1).unwrap();
    assert_eq!(item.durability, Some(80));
    let entries = &item.locations;
    assert_eq!(entries.len(), 2);
    assert_eq!(
        (entries[0].inventory_entity_id, entries[0].quantity),
        (9, 4)
    );
    assert_eq!(
        (entries[1].inventory_entity_id, entries[1].quantity),
        (8, 3)
    );
    assert_eq!(entries[1].owner_type, InventoryOwnerType::Building);
    assert_eq!(entries[1].building_description_id, Some(6));
    assert_eq!(entries[1].building_name.as_deref(), Some("Depot"));
    assert_eq!(entries[1].inventory_index, 1);
    assert_eq!(entries[1].player_owner_entity_id, 55);
}
