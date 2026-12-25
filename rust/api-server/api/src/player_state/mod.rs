pub(crate) mod bitcraft;
pub(crate) mod activity;
pub(crate) mod equipment;
mod placeables;
pub(crate) mod stats;

use crate::{AppRouter, AppState};
use axum::{Json, Router};
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use entity::player_state::TeleportLocation;
use entity::vault_state_collectibles::VaultStateCollectibleWithDesc;
use entity::{mobile_entity_state, player_state, player_username_state};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};
use serde::{Deserialize, Serialize};
use service::Query as QueryCore;
use std::collections::HashMap;
use tracing::error;
use ts_rs::TS;

pub(crate) fn get_routes() -> AppRouter {
    Router::new()
        .route("/world-map/player-names", axum::routing::get(atlas_player_names))
        .route("/players", axum_codec::routing::get(list_players).into())
        .route(
            "/players/{id}",
            axum_codec::routing::get(find_player_by_id).into(),
        )
        .route(
            "/api/bitcraft/players",
            axum_codec::routing::get(list_players).into(),
        )
        .route(
            "/api/bitcraft/players/{id}",
            axum_codec::routing::get(find_player_by_id).into(),
        )
        .route(
            "/api/bitcraft/players/{id}/location",
            axum_codec::routing::get(player_location).into(),
        )
        .route("/api/bitcraft/players/{id}/crafting", axum_codec::routing::get(crate::crafting::claim::player_crafts).into())
        .route("/api/bitcraft/players/{id}/placeables", axum_codec::routing::get(placeables::player_placeables).into())
        .route("/api/bitcraft/players/{id}/farming", axum_codec::routing::get(placeables::player_farming).into())
        .route("/api/bitcraft/players/{id}/placeable-summary", axum_codec::routing::get(placeables::summary).into())
        .route("/api/bitcraft/players/{id}/stats", axum_codec::routing::get(player_stats).into())
        .route(
            "/api/bitcraft/players/{id}/equipment",
            axum_codec::routing::get(equipment::player_equipment).into(),
        )
        .route(
            "/api/bitcraft/equipment-tool-powers",
            axum_codec::routing::get(equipment::tool_powers).into(),
        )
        .route(
            "/api/bitcraft/players/{id}/character-stats",
            axum_codec::routing::get(player_character_stats).into(),
        )
        .route(
            "/api/bitcraft/tool-powers",
            axum_codec::routing::get(tool_powers).into(),
        )
        .route("/api/bitcraft/players/{id}/activity", axum_codec::routing::get(player_activity).into())
        .route("/api/bitcraft/activity/recipe/{kind}/{id}", axum_codec::routing::get(activity_recipe).into())
        .route("/api/bitcraft/resources/{id}/health", axum_codec::routing::get(resource_health).into())
        .route(
            "/api/bitcraft/players/all",
            axum_codec::routing::get(get_all).into(),
        )
}

const ATLAS_NAME_BATCH: usize = 128;

#[derive(Deserialize)]
struct AtlasPlayerNameParams {
    ids: String,
}

fn atlas_name_ids(ids: &str) -> Result<Vec<i64>, StatusCode> {
    if ids.len() >= ATLAS_NAME_BATCH * 21 || ids.split(',').count() > ATLAS_NAME_BATCH {
        return Err(StatusCode::BAD_REQUEST);
    }
    ids.split(',')
        .map(|id| {
            id.parse::<u64>()
                .ok()
                .filter(|id| *id > 0)
                .map(|id| id as i64)
                .ok_or(StatusCode::BAD_REQUEST)
        })
        .collect()
}

async fn atlas_player_names(
    State(state): State<AppState>,
    Query(params): Query<AtlasPlayerNameParams>,
) -> Result<impl axum::response::IntoResponse, StatusCode> {
    let ids = atlas_name_ids(&params.ids)?;
    let names = player_username_state::Entity::find()
        .select_only()
        .column(player_username_state::Column::EntityId)
        .column(player_username_state::Column::Username)
        .filter(player_username_state::Column::EntityId.is_in(ids))
        .into_tuple::<(i64, String)>()
        .all(&state.conn)
        .await
        .map_err(|err| {
            tracing::error!(%err, "Could not load atlas player names");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let names = names
        .into_iter()
        .map(|(id, name)| ((id as u64).to_string(), name))
        .collect::<HashMap<_, _>>();
    Ok(([(header::CACHE_CONTROL, "public, max-age=60")], Json(names)))
}

#[cfg(test)]
#[test]
fn atlas_name_lookup_validates_bounded_batches_and_preserves_exact_ids() {
    assert_eq!(atlas_name_ids("42,18446744073709551615").unwrap(), vec![42, -1]);
    for invalid in ["", "0", "1,bad", "18446744073709551616"] {
        assert!(atlas_name_ids(invalid).is_err());
    }
    assert!(atlas_name_ids(&vec!["42"; ATLAS_NAME_BATCH + 1].join(",")).is_err());
}

async fn player_activity(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<axum_codec::Codec<activity::ActivitySnapshot>, (StatusCode, &'static str)> {
    let id = u64::try_from(id).map_err(|_| (StatusCode::NOT_FOUND, "Player not found"))?;
    activity::player_snapshot(&state, id).map(axum_codec::Codec).ok_or((StatusCode::NOT_FOUND, "Player not found"))
}

#[derive(Serialize)]
struct ActivityRecipe {
    kind: String,
    id: i32,
    name: Option<String>,
    tier: Option<i32>,
    stamina_requirement: Option<f32>,
    max_health: Option<i32>,
}

#[derive(Serialize)]
struct ResourceHealth { health: Option<i32> }

async fn resource_health(
    State(state): State<AppState>, Path(id): Path<i64>,
) -> Result<axum_codec::Codec<ResourceHealth>, StatusCode> {
    let row = entity::resource_health_state::Entity::find_by_id(id).one(&state.conn).await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(axum_codec::Codec(ResourceHealth { health: row.map(|row| row.health) }))
}

async fn activity_recipe(
    State(state): State<AppState>,
    Path((kind, id)): Path<(String, i32)>,
) -> Result<axum_codec::Codec<ActivityRecipe>, (StatusCode, &'static str)> {
    let mut details = ActivityRecipe {
        kind, id, name: None, tier: None, stamina_requirement: None, max_health: None,
    };
    let descriptions = state.catalog.snapshot();
    match details.kind.as_str() {
        "craft" => {
            if let Some(recipe) = state.crafting_recipe_desc.get(&id) {
                use entity::inventory::ItemType;
                details.name = Some(crate::crafting::claim::recipe_name(&descriptions, &recipe));
                details.stamina_requirement = Some(recipe.stamina_requirement);
                details.tier = recipe.crafted_item_stacks.first().and_then(|output| match output.item_type {
                    ItemType::Item => descriptions.items.get(&output.item_id).map(|item| item.tier),
                    ItemType::Cargo => descriptions.cargo.get(&output.item_id).map(|cargo| cargo.tier),
                });
            }
        }
        "gather" => {
            if let Some(recipe) = entity::extraction_recipe_desc::Entity::find_by_id(id).one(&state.conn).await
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Could not load extraction recipe"))? {
                details.stamina_requirement = Some(recipe.stamina_requirement);
                if let Some(id) = recipe.cargo_id.filter(|id| *id != 0) {
                    if let Some(cargo) = descriptions.cargo.get(&id) {
                        details.name = Some(cargo.name.clone());
                        details.tier = Some(cargo.tier);
                    }
                } else if let Some(resource) = entity::resource_desc::Entity::find_by_id(recipe.resource_id).one(&state.conn).await
                    .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Could not load resource"))? {
                    details.name = Some(resource.name);
                    details.tier = Some(resource.tier);
                    details.max_health = resource.max_health;
                }
            }
        }
        _ => return Err((StatusCode::BAD_REQUEST, "Unknown activity recipe kind")),
    };
    Ok(axum_codec::Codec(details))
}

async fn player_stats(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<axum_codec::Codec<stats::StatsSnapshot>, (StatusCode, &'static str)> {
    let player = state.player_state.get(&id).ok_or((StatusCode::NOT_FOUND, "Player not found"))?;
    let stats = match state.regions.disconnected_at_ms(player.region) {
        Some(at) => state.player_stats.snapshot_at(player.region, id as u64, player.signed_in, (at / 1000) as i64),
        None => state.player_stats.snapshot(player.region, id as u64, player.signed_in),
    };
    Ok(axum_codec::Codec(stats))
}

async fn player_character_stats(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<axum_codec::Codec<stats::CharacterStatsSnapshot>, (StatusCode, &'static str)> {
    let player = state
        .player_state
        .get(&id)
        .ok_or((StatusCode::NOT_FOUND, "Player not found"))?;
    Ok(axum_codec::Codec(
        state.player_stats.character_snapshot(player.region, id as u64),
    ))
}

async fn tool_powers(State(state): State<AppState>) -> axum_codec::Codec<Option<stats::ToolPowers>> {
    axum_codec::Codec(state.player_stats.tool_powers())
}

#[derive(Deserialize)]
pub struct ListPlayersParams {
    page: Option<u64>,
    per_page: Option<u64>,
    search: Option<String>,
    online: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct PlayerUsernameStateResponse {
    username_state: HashMap<String, String>,
}
pub(crate) async fn get_all(
    state: State<AppState>,
) -> Result<axum_codec::Codec<PlayerUsernameStateResponse>, (StatusCode, &'static str)> {
    let currently_known_player_username_state = ::entity::player_username_state::Entity::find()
        .all(&state.conn)
        .await
        .unwrap_or(vec![])
        .into_iter()
        .map(|value| (value.entity_id.to_string(), value.username))
        .collect::<HashMap<_, _>>();
    Ok(axum_codec::Codec(PlayerUsernameStateResponse {
        username_state: currently_known_player_username_state,
    }))
}

pub async fn list_players(
    state: State<AppState>,
    Query(params): Query<ListPlayersParams>,
) -> Result<axum_codec::Codec<PlayersResponse>, (StatusCode, &'static str)> {
    let page = params.page.unwrap_or(1);
    let posts_per_page = params.per_page.unwrap_or(5);
    let search = params.search;
    let online = params.online;

    let (players, num_pages) =
        QueryCore::find_players(&state.conn, page, posts_per_page, search, online)
            .await
            .expect("Cannot find player_state in page");

    let merged_player = players
        .into_iter()
        .map(|(player, username)| {
            player_state::PlayerStateMerged {
                entity_id: player.entity_id as u64,
                time_played: player.time_played,
                session_start_timestamp: player.session_start_timestamp,
                time_signed_in: player.time_signed_in,
                sign_in_timestamp: player.sign_in_timestamp,
                signed_in: player.signed_in,
                traveler_tasks_expiration: player.traveler_tasks_expiration,
                teleport_location: player.teleport_location,
                username: username.map(|row| row.username).unwrap_or_default(),
            }
        })
        .collect::<Vec<player_state::PlayerStateMerged>>();

    Ok(axum_codec::Codec(PlayersResponse {
        players: merged_player,
        per_page: posts_per_page,
        total: num_pages.number_of_items,
        page,
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PlayersResponse {
    pub players: Vec<player_state::PlayerStateMerged>,
    #[serde(rename = "perPage")]
    pub per_page: u64,
    pub total: u64,
    pub page: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct FindPlayerByIdResponse {
    pub teleport_location: TeleportLocation,
    pub entity_id: i64,
    pub time_played: i32,
    pub session_start_timestamp: i32,
    pub time_signed_in: i32,
    pub sign_in_timestamp: i32,
    pub signed_in: bool,
    pub traveler_tasks_expiration: i32,
    pub traveler_tasks: HashMap<i32, Vec<entity::traveler_task_state::Model>>,
    pub username: String,
    pub deployables: Vec<VaultStateCollectibleWithDesc>,
    pub claim_id: Option<u64>,
    pub current_claim: CurrentClaim,
    pub claims: Vec<entity::claim_state::Model>,
    pub player_location: Option<mobile_entity_state::Model>,
    pub player_action_state: Option<String>,
    pub player_action_state2: Option<entity::player_action_state::Model>,
    pub current_action_state: Option<entity::player_action_state::Model>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum CurrentClaim {
    Unknown,
    Unclaimed,
    Claim { claim_id: u64, name: Option<String> },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct PlayerLocationUpdate {
    pub entity_id: u64,
    pub location: Option<mobile_entity_state::Model>,
    pub current_claim: CurrentClaim,
}

pub(crate) fn resolve_player_location(
    state: &AppState,
    entity_id: u64,
    location: Option<mobile_entity_state::Model>,
) -> PlayerLocationUpdate {
    use crate::claims::claim_location::ClaimAtLocation;
    let current_claim = match location.as_ref().map(|location| {
        state.claim_locations.lookup(location.region, location.dimension, location.location_x, location.location_z)
    }).unwrap_or(ClaimAtLocation::Unknown) {
        ClaimAtLocation::Unknown => CurrentClaim::Unknown,
        ClaimAtLocation::Unclaimed => CurrentClaim::Unclaimed,
        ClaimAtLocation::Claim(claim_id) => CurrentClaim::Claim {
            claim_id,
            name: state.claim_state.get(&(claim_id as i64)).map(|claim| claim.name.clone()),
        },
    };
    PlayerLocationUpdate { entity_id, location, current_claim }
}

async fn player_location(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<axum_codec::Codec<PlayerLocationUpdate>, (StatusCode, &'static str)> {
    if !state.player_state.contains_key(&id) {
        return Err((StatusCode::NOT_FOUND, "Player not found"));
    }
    let location = state.mobile_entity_state.get(&(id as u64)).map(|row| row.value().clone());
    Ok(axum_codec::Codec(resolve_player_location(&state, id as u64, location)))
}

pub async fn find_player_by_id(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<axum_codec::Codec<FindPlayerByIdResponse>, (StatusCode, &'static str)> {
    let player = state
        .player_state
        .get(&id)
        .map(|player| player.value().clone());

    if player.is_none() {
        return Err((StatusCode::NOT_FOUND, "Player not found"));
    }

    let player = player.unwrap();

    let player_username = player_username_state::Entity::find()
        .filter(player_username_state::Column::EntityId.eq(id))
        .one(&state.conn)
        .await
        .expect("Cannot find player_username");

    let player_username = match player_username {
        Some(player_username) => player_username.username,
        None => "".to_string(),
    };

    let deployables = QueryCore::find_vault_deployable_by_player_with_desc(&state.conn, id)
        .await
        .unwrap_or_else(|error| {
            error!("find_player_by_id -> Error: {error:?}");
            vec![]
        });

    // let deasdasd = QueryCore::find_deployable_entity_by_owner_entity_id(&state.conn, id)
    //     .await
    //     .unwrap_or_else(|error| {
    //         error!("find_player_by_id -> Error: {error:?}");
    //         vec![]
    //     });
    //
    // for deployable in &deasdasd {
    //     if let Some(asd) = state.mobile_entity_state.get(&(deployable.entity_id as u64)) {
    //         tracing::info!("Aas N: {} E: {} R: {} D: {} deployable {}", asd.value().location_z / 3 / 1000, asd.value().location_x / 3 / 1000, asd.value().region, asd.value().dimension, deployable.nickname);
    //     }
    // }

    let player_location = state
        .mobile_entity_state
        .get(&(id as u64))
        .map(|player_location| player_location.clone());

    let resolved_location = resolve_player_location(&state, id as u64, player_location);
    let claim_id = match &resolved_location.current_claim {
        CurrentClaim::Claim { claim_id, .. } => Some(*claim_id),
        _ => None,
    };

    let player_action_state2 = state
        .player_action_state
        .get(&(id as u64))
        .map(|player_action_state| player_action_state.value().clone());
    let player_action_state = player_action_state2
        .as_ref()
        .map(|player_action_state| player_action_state.action_type.get_action_name());

    //TODO FIX IT SO that it works with the correct type
    let current_action_state = None;

    let claim_ids = state
        .player_to_claim_id_cache
        .get(&(player.entity_id as u64))
        .map(|ids| ids.iter().copied().collect::<Vec<_>>())
        .unwrap_or_default();
    let claims = claim_ids
        .into_iter()
        .filter_map(|id| {
            state
                .claim_state
                .get(&(id as i64))
                .map(|claim| claim.value().clone())
        })
        .collect();

    let traveler_tasks_db =
        QueryCore::get_traveler_task_state_by_player_entity_ids(&state.conn, vec![id])
            .await
            .unwrap_or_else(|error| {
                error!("find_player_by_id -> Error: {error:?}");
                vec![]
            });

    let mut traveler_tasks: HashMap<_, _> = HashMap::new();
    for task in traveler_tasks_db {
        let traveler_task = traveler_tasks
            .entry(task.traveler_id)
            .or_insert_with(Vec::new);
        traveler_task.push(task);
    }

    Ok(axum_codec::Codec(FindPlayerByIdResponse {
        entity_id: player.entity_id,
        time_played: player.time_played,
        session_start_timestamp: player.session_start_timestamp,
        time_signed_in: player.time_signed_in,
        sign_in_timestamp: player.sign_in_timestamp,
        signed_in: player.signed_in,
        teleport_location: player.teleport_location,
        traveler_tasks_expiration: player.traveler_tasks_expiration,
        traveler_tasks,
        username: player_username,
        deployables,
        player_location: resolved_location.location,
        claim_id,
        current_claim: resolved_location.current_claim,
        claims,
        player_action_state,
        player_action_state2,
        current_action_state,
    }))
}

#[cfg(test)]
#[tokio::test]
async fn player_directory_fetches_names_with_the_page_and_preserves_filters() {
    use sea_orm::{DbBackend, MockDatabase, Value};
    use std::collections::BTreeMap;

    let player = player_state::Model {
        entity_id: 7,
        teleport_location: TeleportLocation {
            location: player_state::OffsetCoordinatesSmallMessage { x: 1, z: 1, dimension: 1 },
            location_type: player_state::TeleportLocationType::BirthLocation,
        },
        time_played: 0,
        session_start_timestamp: 0,
        time_signed_in: 0,
        sign_in_timestamp: 0,
        signed_in: false,
        traveler_tasks_expiration: 0,
        region: 1,
    };
    for online in [None, Some(false)] {
        let username = online.map(|_| player_username_state::Model {
            entity_id: 7,
            username: "Alice".into(),
            region: 1,
        });
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([[BTreeMap::from([("num_items", Value::from(1_i64))])]])
            .append_query_results([[(player.clone(), username)]])
            .into_connection();
        let state = AppState::new(db, tokio::sync::mpsc::unbounded_channel().0, Default::default());
        let params = ListPlayersParams {
            page: None, per_page: None, search: online.map(|_| "Ali".into()), online,
        };
        let response = list_players(State(state.clone()), Query(params)).await.unwrap().0;
        assert_eq!(response.players[0].username, if online.is_some() { "Alice" } else { "" });
        let log = state.conn.clone().into_transaction_log();
        assert_eq!(log.len(), 2);
        let sql = &log[1].statements()[0].sql;
        assert!(sql.contains("LEFT JOIN \"player_username_state\""), "{sql}");
        assert_eq!(sql.contains("IS NOT NULL"), online.is_some());
        assert_eq!(sql.contains("similarity("), online.is_some());
        assert!(!sql.contains(" IN (SELECT"));
    }
}

#[cfg(test)]
mod current_location_tests {
    use super::*;
    use game_module::module_bindings::{ClaimTileState, LocationState};

    #[test]
    fn location_resolves_claim_unclaimed_and_unknown() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(Default::default(), tx, Default::default());
        let location = mobile_entity_state::Model {
            entity_id: 1, chunk_index: 5, timestamp: 0, location_x: 1000, location_z: 2000,
            destination_x: 1000, destination_z: 2000, dimension: 1, is_walking: false, region: 2,
        };
        assert!(matches!(resolve_player_location(&state, 1, Some(location.clone())).current_claim, CurrentClaim::Unknown));
        state.claim_locations.reset(2);
        state.claim_locations.claims_initial(2, &[ClaimTileState { entity_id: 42, claim_id: 99 }]);
        state.claim_locations.locations_initial(2, &[LocationState { entity_id: 42, chunk_index: 5, x: 1, z: 2, dimension: 1 }]);
        state.claim_locations.finish_initial(2);
        state.claim_state.insert(99, entity::claim_state::Model {
            entity_id: 99, owner_player_entity_id: 1, owner_building_entity_id: 0,
            name: "Test claim".into(), neutral: false, region: 2,
        });
        assert!(matches!(resolve_player_location(&state, 1, Some(location.clone())).current_claim,
            CurrentClaim::Claim { claim_id: 99, name: Some(name) } if name == "Test claim"));
        state.claim_locations.claim(2, 42, None);
        assert!(matches!(resolve_player_location(&state, 1, Some(location)).current_claim, CurrentClaim::Unclaimed));
        assert!(matches!(resolve_player_location(&state, 1, None).current_claim, CurrentClaim::Unknown));
    }
}
