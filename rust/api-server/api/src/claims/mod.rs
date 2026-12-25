pub(crate) mod bitcraft;
#[cfg(test)]
mod building_tier_tests;
mod cached_claim_worker;
pub(crate) mod claim_local_state;
pub(crate) mod claim_location;
pub(crate) mod claim_member_state;
pub(crate) mod claim_state;
mod detail_inventory;
pub(crate) mod events;
mod map;
mod map_buildings;
pub(crate) mod map_details;
pub(crate) mod member_cache;

pub(crate) use map::ClaimMapCache;

use crate::inventory::InventoryChangesParams;
use crate::{AppRouter, AppState};
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use entity::inventory::{ItemExpended, ItemType, ResolvedInventory};
use entity::shared::location::Location;
use entity::{building_state, claim_tech_desc, inventory_changelog};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};
use service::Query as QueryCore;
use crate::skill_descriptions::skill_sort_key;
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};
use tracing::error;
use ts_rs::TS;

fn starter_claim_tier(upgrades: &[claim_tech_desc::Model]) -> i32 {
    upgrades
        .iter()
        .filter(|upgrade| upgrade.tech_type == claim_tech_desc::ClaimTechType::StarterTech)
        .min_by_key(|upgrade| upgrade.id)
        .map_or(2, |upgrade| upgrade.tier)
}

fn is_claim_tier_upgrade(tech_type: &claim_tech_desc::ClaimTechType) -> bool {
    use claim_tech_desc::ClaimTechType;
    matches!(tech_type, ClaimTechType::Homestead | ClaimTechType::Settlement)
}

fn claim_progression(upgrades: &[claim_tech_desc::Model], learned: &[i32], building_tiers: &HashSet<i32>) -> (i32, i32) {
    learned_progression(
        starter_claim_tier(upgrades),
        upgrades.iter().filter(|upgrade| learned.contains(&upgrade.id)),
        building_tiers,
    )
}

fn learned_progression<'a>(
    starter: i32,
    learned: impl Iterator<Item = &'a claim_tech_desc::Model>,
    building_tiers: &HashSet<i32>,
) -> (i32, i32) {
    use claim_tech_desc::ClaimTechType;
    let mut tier = None;
    let mut rank = None;
    for tech in learned.filter(|tech| is_claim_tier_upgrade(&tech.tech_type)) {
        tier = tier.max(Some(tech.tier));
        if building_tiers.contains(&tech.tier) {
            // Even ranks are Townships; the preceding odd rank is the same-tier Homestead.
            rank = rank.max(Some(tech.tier * 2 - i32::from(tech.tech_type == ClaimTechType::Homestead)));
        }
    }
    (tier.unwrap_or(starter), rank.unwrap_or(starter * 2))
}

#[derive(sea_orm::FromQueryResult)]
struct BuildingTierRow {
    id: i64,
    functions: Vec<entity::building_desc::Function>,
    name: String,
    icon_asset_name: String,
}

type BuildingCounts = HashMap<i64, HashMap<i64, u32>>;

async fn building_counts(
    conn: &sea_orm::DatabaseConnection,
    claims: &[i64],
) -> Result<BuildingCounts, sea_orm::DbErr> {
    use building_state::Column::{BuildingDescriptionId, ClaimEntityId, EntityId};
    use sea_orm::QuerySelect;
    let mut counts = BuildingCounts::new();
    if claims.is_empty() {
        return Ok(counts);
    }
    let rows = building_state::Entity::find()
        .select_only()
        .columns([BuildingDescriptionId, ClaimEntityId])
        .column_as(EntityId.count(), "building_count")
        .filter(ClaimEntityId.is_in(claims.iter().copied()))
        .group_by(BuildingDescriptionId)
        .group_by(ClaimEntityId)
        .into_tuple::<(i32, i64, i64)>()
        .all(conn)
        .await?;
    for (desc, claim, count) in rows {
        counts.entry(i64::from(desc)).or_default().insert(claim, count as u32);
    }
    Ok(counts)
}

async fn building_tiers_by_claim(
    state: &AppState,
    buildings: &[building_state::Model],
    include_stations: bool,
) -> Result<(HashMap<i64, HashSet<i32>>, HashMap<i64, Vec<ClaimStation>>), sea_orm::DbErr> {
    // The detail response also needs the individual buildings.
    let mut counts = BuildingCounts::new();
    for building in buildings {
        let claims = counts
            .entry(i64::from(building.building_description_id))
            .or_default();
        *claims.entry(building.claim_entity_id).or_default() += 1;
    }
    resolve_building_counts(state, counts, include_stations).await
}

async fn resolve_building_counts(
    state: &AppState,
    counts: BuildingCounts,
    include_stations: bool,
) -> Result<(HashMap<i64, HashSet<i32>>, HashMap<i64, Vec<ClaimStation>>), sea_orm::DbErr> {
    use entity::building_desc::{Column, Entity, Function};
    use sea_orm::QuerySelect;

    let mut tiers: HashMap<i64, HashSet<i32>> = HashMap::new();
    let mut stations: HashMap<i64, HashMap<(i32, bool), ClaimStation>> = HashMap::new();
    let mut seen = HashSet::new();
    let mut record = |id: i64, functions: &[Function], name: &str, icon: &str| {
        let claims = &counts[&id];
        for &claim_id in claims.keys() {
            tiers
                .entry(claim_id)
                .or_default()
                .extend(functions.iter().map(|f| f.level));
        }
        if !include_stations {
            return;
        }

        seen.clear();
        for function in functions {
            for passive in [false, true] {
                let has_slots = if passive {
                    function.refining_slots > 0 || function.refining_cargo_slots > 0
                } else {
                    function.crafting_slots > 0
                };
                if !has_slots || !seen.insert((function.function_type, passive)) {
                    continue;
                }
                for (&claim_id, &count) in claims {
                    add_station(
                        stations.entry(claim_id).or_default(),
                        ClaimStation {
                            id,
                            function_type: function.function_type,
                            tier: function.level,
                            name: name.to_owned(),
                            icon_asset_name: icon.to_owned(),
                            crafting: !passive,
                            passive,
                            count,
                        },
                    );
                }
            }
        }
    };

    let mut missing = Vec::new();
    for &id in counts.keys() {
        if let Some(desc) = state.building_desc.get(&id) {
            record(id, &desc.functions, &desc.name, &desc.icon_asset_name);
        } else {
            missing.push(id);
        }
    }
    if !missing.is_empty() {
        // Live updates and removals can precede their DB flush. Never publish fallback
        // rows to the cache, and prefer any descriptor received while we were waiting.
        let rows = Entity::find()
            .select_only()
            .columns([
                Column::Id,
                Column::Functions,
                Column::Name,
                Column::IconAssetName,
            ])
            .filter(Column::Id.is_in(missing.iter().copied()))
            .into_model::<BuildingTierRow>()
            .all(&state.conn)
            .await?
            .into_iter()
            .map(|row| (row.id, row))
            .collect::<HashMap<_, _>>();
        for id in missing {
            if let Some(desc) = state.building_desc.get(&id) {
                record(id, &desc.functions, &desc.name, &desc.icon_asset_name);
            } else if let Some(row) = rows.get(&id) {
                record(id, &row.functions, &row.name, &row.icon_asset_name);
            }
        }
    }
    let stations = stations
        .into_iter()
        .map(|(claim_id, stations)| {
            let mut stations: Vec<_> = stations.into_values().collect();
            stations.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
            (claim_id, stations)
        })
        .collect();
    Ok((tiers, stations))
}

fn add_station(stations: &mut HashMap<(i32, bool), ClaimStation>, candidate: ClaimStation) {
    let key = (candidate.function_type, candidate.passive);
    match stations.entry(key) {
        std::collections::hash_map::Entry::Vacant(entry) => {
            entry.insert(candidate);
        }
        std::collections::hash_map::Entry::Occupied(mut entry) => {
            let current = entry.get_mut();
            let count = current.count + candidate.count;
            if candidate.tier > current.tier
                || (candidate.tier == current.tier && candidate.id < current.id)
            {
                *current = candidate;
            }
            current.count = count;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ClaimStation {
    pub id: i64,
    pub function_type: i32,
    pub tier: i32,
    pub name: String,
    pub icon_asset_name: String,
    pub crafting: bool,
    pub passive: bool,
    pub count: u32,
}

#[cfg(test)]
mod claim_tier_tests {
    use super::*;
    use claim_tech_desc::ClaimTechType;

    #[test]
    fn station_summary_keeps_highest_tier_and_counts_all_tiers() {
        let mut stations = HashMap::new();
        let station = |id, tier, function_type, passive: bool| ClaimStation {
            id, function_type, tier, name: format!("Station {id}"), icon_asset_name: String::new(),
            crafting: !passive, passive, count: 1,
        };
        add_station(&mut stations, station(10, 3, 20, false));
        add_station(&mut stations, station(11, 5, 20, false));
        add_station(&mut stations, station(12, 2, 20, false));
        add_station(&mut stations, station(13, 4, 20, true));
        assert_eq!(stations[&(20, false)].tier, 5);
        assert_eq!(stations[&(20, false)].id, 11);
        assert_eq!(stations[&(20, false)].count, 3);
        assert_eq!(stations[&(20, true)].count, 1);
    }

    fn upgrade(id: i32, tier: i32, tech_type: ClaimTechType) -> claim_tech_desc::Model {
        claim_tech_desc::Model {
            id,
            name: String::new(),
            description: String::new(),
            tier,
            tech_type,
            supplies_cost: 0,
            research_time: 0,
            requirements: vec![],
            input: vec![],
            members: 0,
            area: 0,
            supplies: 0,
            xp_to_mint_hex_coin: 0,
            unlocks_techs: vec![],
        }
    }

    #[test]
    fn uses_starter_tier_until_a_claim_upgrade_is_learned() {
        let upgrades = vec![
            upgrade(1, 2, ClaimTechType::StarterTech),
            upgrade(300, 3, ClaimTechType::TierUpgrade),
            upgrade(2, 3, ClaimTechType::Homestead),
        ];
        let tiers = HashSet::from([3]);
        assert_eq!(claim_progression(&upgrades, &[], &tiers), (2, 4));
        assert_eq!(claim_progression(&upgrades, &[300], &tiers), (2, 4));
        assert_eq!(claim_progression(&[], &[], &tiers), (2, 4));
    }

    #[test]
    fn uses_highest_learned_homestead_or_township_tier() {
        let upgrades = vec![
            upgrade(1, 2, ClaimTechType::StarterTech),
            upgrade(2, 3, ClaimTechType::Homestead),
            upgrade(3, 5, ClaimTechType::Homestead),
            upgrade(4, 4, ClaimTechType::Settlement),
            upgrade(5, 9, ClaimTechType::Mining),
        ];
        let tiers = HashSet::from([3, 4, 5]);
        assert_eq!(claim_progression(&upgrades, &[3, 2, 5], &tiers), (5, 9));
        assert_eq!(claim_progression(&upgrades, &[4], &tiers), (4, 8));
        assert_eq!(claim_progression(&upgrades, &[5], &tiers), (2, 4));
        assert_eq!(claim_progression(&upgrades, &[2], &tiers), (3, 5));
        let township = upgrade(6, 3, ClaimTechType::Settlement);
        assert_eq!(claim_progression(&[township], &[6], &tiers), (3, 6));
        assert_eq!(claim_progression(&upgrades, &[3, 2], &HashSet::from([3])), (5, 5));
        assert_eq!(claim_progression(&upgrades, &[3, 2], &HashSet::from([4])), (5, 4));
    }

    #[tokio::test]
    async fn map_returns_public_overworld_markers_with_exact_ids_and_claim_tiers() {
        use axum::{
            body::{Body, to_bytes},
            http::Request,
        };
        use sea_orm::{DatabaseBackend, MockDatabase, Value};
        use std::collections::BTreeMap;
        use tower::ServiceExt;

        let claim_id = 504_403_158_266_578_089_i64;
        let learned = vec![10, 11, 12];
        let conn = MockDatabase::new(DatabaseBackend::Postgres)
            .append_query_results([[BTreeMap::from([
                ("entity_id", Value::from(claim_id)),
                ("learned", Value::from(learned.clone())),
            ])]])
            .into_connection();
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(conn, tx, Default::default());
        let upgrades = [
            upgrade(10, 2, ClaimTechType::StarterTech),
            upgrade(11, 5, ClaimTechType::Settlement),
            upgrade(12, 9, ClaimTechType::Mining),
        ];
        for tech in &upgrades {
            state.claim_tech_desc.insert(tech.id, tech.clone());
        }
        for (id, dimension) in [(claim_id, 1), (claim_id + 1, 2)] {
            state.claim_state.insert(
                id,
                entity::claim_state::Model {
                    entity_id: id,
                    owner_player_entity_id: 0,
                    owner_building_entity_id: 0,
                    name: "Map claim".into(),
                    neutral: false,
                    region: 13,
                },
            );
            state.claim_local_state.insert(
                id as u64,
                entity::claim_local_state::Model {
                    entity_id: id,
                    supplies: 0,
                    building_maintenance: 0.0,
                    num_tiles: 42,
                    num_tile_neighbors: 0,
                    location: Some(Location {
                        x: 1201,
                        z: 1233,
                        dimension,
                    }),
                    treasury: 0,
                    xp_gained_since_last_coin_minting: 0,
                    supplies_purchase_threshold: 0,
                    supplies_purchase_price: 0.0,
                    building_description_id: 0,
                    region: 13,
                },
            );
        }
        let response = get_routes()
            .with_state(state)
            .oneshot(
                Request::builder()
                    .uri("/world-map/claims")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let tier = claim_progression(&upgrades, &learned, &HashSet::new()).0;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!([{
                "id": claim_id.to_string(), "name": "Map claim", "tier": tier,
                "region": 13, "x": 1201, "z": 1233, "tiles": 42, "members": 0
            }])
        );
    }

}

pub(crate) fn get_routes() -> AppRouter {
    Router::new()
        .route("/world-map/claims", axum::routing::get(map::list))
        .route("/world-map/claim-rosters", axum::routing::get(map::rosters))
        .route("/world-map/claim-details", axum::routing::get(map_details::get))
        .route("/world-map/buildings", axum::routing::get(map_buildings::get))
        .route("/world-map/roads", axum::routing::get(crate::websocket::atlas_roads::get))
        .route("/api/bitcraft/claims/{id}/crafting", axum_codec::routing::get(crate::crafting::claim::list).into())
        .route("/api/bitcraft/claims/{id}/crafting/activity", axum_codec::routing::get(crate::crafting::claim::activity).into())
        .route(
            "/claims/{id}/events",
            axum_codec::routing::get(events::list).into(),
        )
        .route(
            "/api/bitcraft/claims/{id}/events",
            axum_codec::routing::get(events::list).into(),
        )
        .route("/claims", axum_codec::routing::get(list_claims).into())
        .route(
            "/claims/names",
            axum_codec::routing::get(get_claim_names).into(),
        )
        .route(
            "/api/bitcraft/claims",
            axum_codec::routing::get(list_claims).into(),
        )
        .route(
            "/api/bitcraft/claims/{id}",
            axum_codec::routing::get(get_claim).into(),
        )
        .route(
            "/claims/{id}/auction_listings",
            axum_codec::routing::get(get_claim_auction_listings).into(),
        )
        .route(
            "/api/bitcraft/claims/{id}/auction_listings",
            axum_codec::routing::get(get_claim_auction_listings).into(),
        )
        // .route(
        //     "/claims/{id}",
        //     axum_codec::routing::get(find_claim_descriptions).into(),
        // )
        .route(
            "/claims/tiles/{id}",
            axum_codec::routing::get(get_claim_tiles).into(),
        )
        .route(
            "/claims/inventory_changelog/{id}",
            axum_codec::routing::get(get_claim_inventory_change_log).into(),
        )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct ClaimDescriptionState {
    pub entity_id: i64,
    pub owner_player_entity_id: i64,
    pub owner_building_entity_id: i64,
    pub name: String,
    pub supplies: i32,
    pub building_maintenance: f32,
    pub members: Vec<ClaimDescriptionStateMember>,
    pub num_tiles: i32,
    pub extensions: i32,
    pub neutral: bool,
    pub location: Option<Location>,
    pub treasury: i32,
    pub running_upgrade: Option<claim_tech_desc::Model>,
    pub running_upgrade_started: Option<entity::shared::timestamp::Timestamp>,
    pub tier: Option<i32>,
    pub rank: i32,
    pub stations: Vec<ClaimStation>,
    pub upgrades: Vec<claim_tech_desc::Model>,
    pub xp_gained_since_last_coin_minting: i32,
    pub region: entity::shared::Region,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ClaimSummaryResponse {
    pub name: String,
    pub region: entity::shared::Region,
    pub location: Option<Location>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ClaimDescriptionStateWithInventoryAndPlayTime {
    pub entity_id: i64,
    pub owner_player_entity_id: i64,
    pub owner_building_entity_id: i64,
    pub name: String,
    pub region: entity::shared::Region,
    pub supplies: i32,
    pub building_maintenance: f32,
    pub members: HashMap<i64, ClaimDescriptionStateMember>,
    pub num_tiles: i32,
    pub extensions: i32,
    pub neutral: bool,
    pub location: Option<Location>,
    pub treasury: i32,
    pub xp_gained_since_last_coin_minting: i32,
    pub running_upgrade: Option<claim_tech_desc::Model>,
    pub running_upgrade_started: Option<entity::shared::timestamp::Timestamp>,
    pub tier: Option<i32>,
    pub rank: i32,
    pub upgrades: Vec<claim_tech_desc::Model>,
    pub learned_upgrades: Vec<i32>,
    pub inventorys: HashMap<String, Vec<entity::inventory::ExpendedRefrence>>,
    pub inventory_locations: HashMap<String, Vec<InventoryItemLocation>>,
    pub tool_inventorys: HashMap<String, Vec<entity::inventory::ExpendedRefrence>>,
    pub tool_inventory_locations: HashMap<String, Vec<InventoryItemLocation>>,
    pub traveler_tasks: HashMap<String, HashMap<i32, Vec<i64>>>,
    pub traveler_player_tasks:
        HashMap<String, HashMap<i64, HashMap<i32, Vec<entity::traveler_task_state::Model>>>>,
    pub time_signed_in: u64,
    pub building_states: Vec<building_state::Model>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) enum InventoryOwnerType {
    Player,
    Building,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct InventoryLocationEntry {
    pub inventory_entity_id: i64,
    pub owner_entity_id: i64,
    pub player_owner_entity_id: i64,
    pub inventory_index: i32,
    pub cargo_index: i32,
    pub owner_type: InventoryOwnerType,
    pub owner_name: Option<String>,
    pub building_name: Option<String>,
    pub building_description_id: Option<i32>,
    pub quantity: i32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct InventoryItemLocation {
    pub item_id: i32,
    pub item: ItemExpended,
    pub item_type: ItemType,
    pub durability: Option<i32>,
    pub locations: Vec<InventoryLocationEntry>,
}

#[derive(Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct ClaimResponse {
    pub claims: Vec<ClaimDescriptionState>,
    #[serde(rename = "perPage")]
    pub per_page: u64,
    pub total: u64,
    pub page: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct ClaimAuctionListingsResponse {
    pub buy_orders: Vec<entity::auction_listing_state::AuctionListingState>,
    pub sell_orders: Vec<entity::auction_listing_state::AuctionListingState>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct ClaimDescriptionStateMember {
    pub entity_id: i64,
    pub user_name: String,
    pub inventory_permission: bool,
    pub build_permission: bool,
    pub officer_permission: bool,
    pub co_owner_permission: bool,
    pub online_state: OnlineState,
    pub skills_ranks: Option<IndexMap<String, i64>>,
    pub inventory: Option<ResolvedInventory>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) enum OnlineState {
    Online,
    Offline,
}

pub(crate) async fn get_claim_tiles(
    state: State<AppState>,
    Path(id): Path<u64>,
) -> Result<axum_codec::Codec<Vec<entity::claim_tile_state::Model>>, (StatusCode, &'static str)> {
    let mut claim_tiles = Vec::new();
    let mut seen = HashSet::new();
    state
        .claim_tile_state
        .iter_async(|key, tile| {
            if tile.claim_id == id && seen.insert(*key) {
                claim_tiles.push(tile.clone());
            }
            true
        })
        .await;

    Ok(axum_codec::Codec(claim_tiles))
}

pub(crate) async fn get_claim_auction_listings(
    state: State<AppState>,
    Path(id): Path<u64>,
) -> Result<axum_codec::Codec<ClaimAuctionListingsResponse>, (StatusCode, &'static str)> {
    let buy_orders = crate::auction_listing_state::orders_in_claim(&state.buy_order_state, id).await;
    let sell_orders = crate::auction_listing_state::orders_in_claim(&state.sell_order_state, id).await;

    Ok(axum_codec::Codec(ClaimAuctionListingsResponse {
        buy_orders,
        sell_orders,
    }))
}

// Both Bank and Regional Bank use this building function.
const BANK_FUNCTION_TYPE: i32 = 622_192_982;
const SETTLEMENT_STASH_FUNCTION_TYPE: i32 = 1_721_785_854;

fn is_excluded_building_inventory(function_types: impl IntoIterator<Item = i32>) -> bool {
    function_types
        .into_iter()
        .any(|id| matches!(id, BANK_FUNCTION_TYPE | SETTLEMENT_STASH_FUNCTION_TYPE))
}

#[cfg(test)]
mod excluded_building_inventory_tests {
    use super::*;

    #[test]
    fn identifies_excluded_functions_among_other_building_functions() {
        assert!(is_excluded_building_inventory([1, BANK_FUNCTION_TYPE]));
        assert!(is_excluded_building_inventory([1, SETTLEMENT_STASH_FUNCTION_TYPE]));
        assert!(!is_excluded_building_inventory([1, 3]));
        assert!(!is_excluded_building_inventory([]));
    }
}

pub(crate) async fn get_claim_inventory_change_log(
    state: State<AppState>,
    Path(id): Path<i64>,
    Query(params): Query<InventoryChangesParams>,
) -> Result<axum_codec::Codec<Vec<inventory_changelog::Model>>, (StatusCode, &'static str)> {
    let building_states = QueryCore::find_building_state_by_claim_id(&state.conn, id)
        .await
        .unwrap_or_else(|err| {
            error!("Error loading building states: {err}");
            vec![]
        });

    let building_inventories_ids = building_states
        .iter()
        .map(|building| building.entity_id)
        .collect();

    let inventory_ids = QueryCore::find_inventory_entity_ids_by_owner_entity_ids(
        &state.conn,
        building_inventories_ids,
    )
    .await
    .unwrap_or_else(|err| {
        error!("Error loading find_inventory_entity_ids_by_owner_entity_ids: {err}");
        vec![]
    });
    let (start_time, end_time) = params.parsed_day_range()?;
    let item_filters = params.item_filters()?;

    let (inventory_changes, _num_pages) = QueryCore::find_inventory_changes_by_entity_ids(
        &state.conn,
        inventory_ids,
        1000,
        start_time,
        end_time,
        item_filters,
        params.user_id,
    )
    .await
    .map_err(|e| {
        error!("Error: {e:?}");

        (StatusCode::INTERNAL_SERVER_ERROR, "Unexpected error")
    })?;
    Ok(axum_codec::Codec(inventory_changes))
}

pub(crate) async fn get_claim_names(
    state: State<AppState>,
) -> Result<axum_codec::Codec<HashMap<i64, ClaimSummaryResponse>>, (StatusCode, &'static str)> {
    let mut claims = HashMap::new();

    let claim_summaries = state
        .claim_state
        .iter()
        .map(|claim| (claim.entity_id, claim.name.clone(), claim.region))
        .collect::<Vec<_>>();
    for (id, name, region) in claim_summaries {
        let location = state
            .claim_local_state
            .get(&(id as u64))
            .and_then(|claim_local_state| claim_local_state.location.clone());

        claims.insert(
            id,
            ClaimSummaryResponse {
                name,
                region,
                location,
            },
        );
    }

    Ok(axum_codec::Codec(claims))
}

pub(crate) async fn get_claim(
    state: State<AppState>,
    Path(id): Path<u64>,
) -> Result<
    axum_codec::Codec<ClaimDescriptionStateWithInventoryAndPlayTime>,
    (StatusCode, &'static str),
> {
    let cached_claim = state
        .claim_state
        .get(&(id as i64))
        .map(|claim| claim.value().clone());
    let claim = match cached_claim {
        Some(claim) => claim,
        None => {
            let claim = QueryCore::find_claim_state(&state.conn, id as i64)
                .await
                .expect("Cannot find posts in page");
            if claim.is_none() {
                return Err((StatusCode::NOT_FOUND, "Claim not found"));
            }

            claim.unwrap()
        }
    };

    let claim_tech_state = QueryCore::find_claim_tech_state_by_id(&state.conn, claim.entity_id)
        .await
        .expect("Cannot find claim tech state");

    let claim_local_state = state
        .claim_local_state
        .get(&(claim.entity_id as u64))
        .map(|claim| claim.value().clone());

    let player_ids = state
        .claim_member_state
        .get(&(claim.entity_id as u64))
        .map_or(vec![], |claim_members| {
            claim_members
                .values()
                .map(|member| member.player_entity_id)
                .collect()
        });

    let mut currently_known_player_username_state = ::entity::player_username_state::Entity::find()
        .filter(::entity::player_username_state::Column::EntityId.is_in(player_ids))
        .all(&state.conn)
        .await
        .unwrap_or(vec![])
        .into_iter()
        .map(|value| (value.entity_id, value.username))
        .collect::<HashMap<_, _>>();

    let claim_member_state = state
        .claim_member_state
        .get(&(claim.entity_id as u64))
        .map_or(vec![], |claim_members| {
            claim_members
                .values()
                .map(|member| ClaimDescriptionStateMember {
                    entity_id: member.player_entity_id,
                    user_name: currently_known_player_username_state
                        .remove(&member.player_entity_id)
                        .unwrap_or_else(|| member.user_name.clone()),
                    inventory_permission: member.inventory_permission,
                    build_permission: member.build_permission,
                    officer_permission: member.officer_permission,
                    co_owner_permission: member.co_owner_permission,
                    online_state: OnlineState::Offline,
                    skills_ranks: Some(IndexMap::new()),
                    inventory: None,
                })
                .collect()
        });

    let mut claim = ClaimDescriptionState {
        entity_id: claim.entity_id,
        owner_player_entity_id: claim.owner_player_entity_id,
        owner_building_entity_id: claim.owner_building_entity_id,
        name: claim.name,
        supplies: 0,
        building_maintenance: 0.0,
        members: claim_member_state,
        num_tiles: 0,
        extensions: 0,
        neutral: false,
        location: Default::default(),
        treasury: 0,
        region: claim.region,
        running_upgrade: None,
        running_upgrade_started: None,
        tier: None,
        rank: 4,
        stations: vec![],
        upgrades: vec![],
        xp_gained_since_last_coin_minting: 0,
    };

    let mut all_upgrades = state
        .claim_tech_desc
        .iter()
        .map(|entry| entry.value().clone())
        .collect::<Vec<claim_tech_desc::Model>>();
    all_upgrades.sort_by_key(|desc| desc.id);
    claim.upgrades = all_upgrades;

    if let Some(claim_local_state) = claim_local_state {
        claim.supplies = claim_local_state.supplies;
        claim.building_maintenance = claim_local_state.building_maintenance;
        claim.num_tiles = claim_local_state.num_tiles;
        claim.treasury = claim_local_state.treasury;
        claim.location = claim_local_state.location.clone();
        claim.xp_gained_since_last_coin_minting =
            claim_local_state.xp_gained_since_last_coin_minting;
    }

    let mut learned_upgrades = Vec::new();
    let building_states = QueryCore::find_building_state_by_claim_id(&state.conn, claim.entity_id)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Cannot load claim buildings"))?;
    // Only the list response includes stations; detail needs the tiers for rank.
    let (building_tiers, _) = building_tiers_by_claim(&state, &building_states, false)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Cannot load building descriptions"))?;
    let empty_tiers = HashSet::new();
    let claim_building_tiers = building_tiers.get(&claim.entity_id).unwrap_or(&empty_tiers);

    match claim_tech_state {
        Some(claim_tech_state) => {
            claim.running_upgrade = if state
                .tech_tier_research_map
                .contains_key(&claim_tech_state.researching)
            {
                Some(
                    state
                        .claim_tech_desc
                        .get(&claim_tech_state.researching)
                        .unwrap()
                        .value()
                        .clone(),
                )
            } else {
                None
            };
            claim.running_upgrade_started = Some(claim_tech_state.start_timestamp);
            learned_upgrades = claim_tech_state.learned;
            let (tier, rank) = claim_progression(&claim.upgrades, &learned_upgrades, claim_building_tiers);
            claim.tier = Some(tier);
            claim.rank = rank;
        }
        None => {
            claim.running_upgrade = None;
            let (tier, rank) = claim_progression(&claim.upgrades, &[], claim_building_tiers);
            claim.tier = Some(tier);
            claim.rank = rank;
        }
    };

    let cached_skills = {
        let skills = state.skill_desc.read();
        (!skills.is_empty()).then(|| {
            skills.values()
                .filter(|skill| skill.skill_category != 0)
                .map(|skill| (skill.id, skill.name.clone()))
                .collect::<Vec<_>>()
        })
    };
    let mut skills = match cached_skills {
        Some(skills) => skills,
        // The DB can lag buffered skill updates/removals. Use fallback rows
        // for this response without publishing them to the live XP worker.
        None => service::Query::skill_descriptions(&state.conn)
            .await
            .map_err(|error| {
                error!("Error: {error}");
                (StatusCode::INTERNAL_SERVER_ERROR, "")
            })?
            .into_iter()
            .filter(|skill| skill.skill_category != 0)
            .map(|skill| (skill.id, skill.name))
            .collect(),
    };
    skills.sort_by(|(a_id, a), (b_id, b)| (skill_sort_key(a), a_id).cmp(&(skill_sort_key(b), b_id)));
    let roster = state.ranking_system.global_leaderboard
        .lookup_players(claim.members.iter().map(|member| member.entity_id));
    let mut scores = Vec::with_capacity(roster.len());
    for member in &mut claim.members {
        member.skills_ranks.get_or_insert_with(IndexMap::new).reserve(skills.len());
    }
    for (skill_id, skill_name) in skills {
        if let Some(a) = state.ranking_system.skill_leaderboard(skill_id) {
            a.read_scores(&roster, &mut scores);
            for (member, &score) in claim.members.iter_mut().zip(&scores) {
                let xp = if let Some(xp) = score {
                    xp
                } else {
                    tracing::warn!(
                        member.entity_id,
                        skill_id,
                        "Could not find player skill experience"
                    );

                    0
                };
                let skills_ranks = member.skills_ranks.get_or_insert_with(IndexMap::new);
                skills_ranks.insert(skill_name.clone(), xp);
            }
        } else {
            continue;
        };
    }

    let mut claim = ClaimDescriptionStateWithInventoryAndPlayTime {
        entity_id: claim.entity_id,
        owner_player_entity_id: claim.owner_player_entity_id,
        owner_building_entity_id: claim.owner_building_entity_id,
        name: claim.name,
        region: claim.region,
        supplies: claim.supplies,
        building_maintenance: claim.building_maintenance,
        members: claim
            .members
            .into_iter()
            .map(|member| (member.entity_id, member))
            .collect(),
        num_tiles: claim.num_tiles,
        extensions: claim.extensions,
        neutral: claim.neutral,
        location: claim.location,
        treasury: claim.treasury,
        running_upgrade: claim.running_upgrade,
        running_upgrade_started: claim.running_upgrade_started,
        xp_gained_since_last_coin_minting: claim.xp_gained_since_last_coin_minting,
        tier: claim.tier,
        rank: claim.rank,
        upgrades: claim.upgrades,
        learned_upgrades,
        inventorys: HashMap::new(),
        inventory_locations: HashMap::new(),
        tool_inventorys: HashMap::new(),
        tool_inventory_locations: HashMap::new(),
        traveler_tasks: HashMap::new(),
        traveler_player_tasks: HashMap::new(),
        time_signed_in: 0,
        building_states,
    };

    detail_inventory::populate(&state, &mut claim).await?;
    Ok(axum_codec::Codec(claim))
}

#[derive(Deserialize)]
pub(crate) struct ListClaimsParams {
    page: Option<u64>,
    per_page: Option<u64>,
    search: Option<String>,
    research: Option<i32>,
    running_upgrade: Option<bool>,
}

pub(crate) async fn list_claims(
    state: State<AppState>,
    Query(params): Query<ListClaimsParams>,
) -> Result<axum_codec::Codec<ClaimResponse>, (StatusCode, &'static str)> {
    let page = params.page.unwrap_or(1);
    let posts_per_page = params.per_page.unwrap_or(25);
    let search = params.search;

    let (claims, num_pages) = QueryCore::find_claim_descriptions(
        &state.conn,
        page,
        posts_per_page,
        search,
        params.research,
        params.running_upgrade,
    )
    .await
    .expect("Cannot find posts in page");

    let ids: Vec<_> = claims.iter().map(|claim| claim.entity_id).collect();
    let claim_tech_states: HashMap<_, _> = QueryCore::find_claim_tech_state_by_ids(&state.conn, ids.clone())
        .await
        .expect("Cannot find claim tech states")
        .into_iter()
        .map(|tech| (tech.entity_id, tech))
        .collect();
    let claim_tech_descs = QueryCore::all_claim_tech_desc(&state.conn)
        .await
        .expect("Cannot find claim tech descs");
    let starter = starter_claim_tier(&claim_tech_descs);
    let by_id: HashMap<_, _> = claim_tech_descs.iter().map(|tech| (tech.id, tech)).collect();
    let counts = building_counts(&state.conn, &ids)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Cannot load claim buildings"))?;
    let (building_tiers, mut stations_by_claim) = resolve_building_counts(&state, counts, true)
        .await
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Cannot load building descriptions"))?;
    let empty_tiers = HashSet::new();

    let claims = claims
        .into_iter()
        .map(|claim_description| {
            let claim_tech_state = claim_tech_states.get(&claim_description.entity_id);

            let claim_local_state = state
                .claim_local_state
                .get(&(claim_description.entity_id as u64))
                .map(|claim| claim.value().clone());

            let claim_member_state = state
                .claim_member_state
                .get(&(claim_description.entity_id as u64))
                .map_or(vec![], |claim_members| {
                    claim_members
                        .values()
                        .map(|member| ClaimDescriptionStateMember {
                            entity_id: member.player_entity_id,
                            user_name: member.user_name.clone(),
                            inventory_permission: member.inventory_permission,
                            build_permission: member.build_permission,
                            officer_permission: member.officer_permission,
                            co_owner_permission: member.co_owner_permission,
                            online_state: OnlineState::Offline,
                            skills_ranks: Some(IndexMap::new()),
                            inventory: None,
                        })
                        .collect()
                });

            let mut claim_description = ClaimDescriptionState {
                entity_id: claim_description.entity_id,
                owner_player_entity_id: claim_description.owner_player_entity_id,
                owner_building_entity_id: claim_description.owner_building_entity_id,
                name: claim_description.name,
                region: claim_description.region,
                supplies: 0,
                building_maintenance: 0.0,
                members: claim_member_state,
                num_tiles: 0,
                extensions: 0,
                neutral: false,
                location: Default::default(),
                treasury: 0,
                running_upgrade: None,
                running_upgrade_started: None,
                tier: None,
                rank: 4,
                stations: stations_by_claim.remove(&claim_description.entity_id).unwrap_or_default(),
                upgrades: vec![],
                xp_gained_since_last_coin_minting: 0,
            };

            if let Some(claim_local_state) = claim_local_state {
                claim_description.supplies = claim_local_state.supplies;
                claim_description.building_maintenance = claim_local_state.building_maintenance;
                claim_description.num_tiles = claim_local_state.num_tiles;
                claim_description.treasury = claim_local_state.treasury;
                claim_description.location = claim_local_state.location.clone();
                claim_description.xp_gained_since_last_coin_minting =
                    claim_local_state.xp_gained_since_last_coin_minting;
            }

            match claim_tech_state {
                Some(claim_tech_state) => {
                    claim_description.running_upgrade = if state
                        .tech_tier_research_map
                        .contains_key(&claim_tech_state.researching)
                    {
                        Some(
                            state
                                .claim_tech_desc
                                .get(&claim_tech_state.researching)
                                .unwrap()
                                .value()
                                .clone(),
                        )
                    } else {
                        None
                    };
                    claim_description.upgrades = claim_tech_state.learned
                        .iter()
                        .filter_map(|id| by_id.get(id).copied())
                        .cloned()
                        .collect::<Vec<claim_tech_desc::Model>>();
                    let (tier, rank) = learned_progression(
                        starter,
                        claim_description.upgrades.iter(),
                        building_tiers.get(&claim_description.entity_id).unwrap_or(&empty_tiers),
                    );
                    claim_description.tier = Some(tier);
                    claim_description.rank = rank;
                }
                None => {
                    claim_description.running_upgrade = None;
                    claim_description.upgrades = vec![];
                    claim_description.tier = Some(starter);
                    claim_description.rank = starter * 2;
                }
            };

            claim_description
        })
        .collect::<Vec<ClaimDescriptionState>>();

    Ok(axum_codec::Codec(ClaimResponse {
        claims,
        per_page: posts_per_page,
        total: num_pages.number_of_items,
        page,
    }))
}
