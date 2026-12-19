use super::{
    ClaimDescriptionStateMember, ClaimDescriptionStateWithInventoryAndPlayTime,
    InventoryItemLocation, InventoryLocationEntry, InventoryOwnerType, OnlineState,
    is_excluded_building_inventory,
};
use crate::AppState;
use crate::catalog::Descriptions;
use crate::inventory::{resolve_contents, resolve_pocket};
use axum::http::StatusCode;
use entity::inventory::{self, ExpendedRefrence, ItemExpended, ItemType, ResolvedInventory};
use entity::traveler_task_state;
use sea_orm::{DbConn, DbErr};
use service::Query;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, hash_map::Entry};

#[cfg(test)]
mod tests;

async fn inventories(db: &DbConn, ids: Vec<i64>) -> Result<Vec<inventory::Model>, DbErr> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Query::get_inventorys_by_owner_entity_ids(db, ids).await
}

pub(super) async fn populate(
    state: &AppState,
    claim: &mut ClaimDescriptionStateWithInventoryAndPlayTime,
) -> Result<(), (StatusCode, &'static str)> {
    // All members can have a belt, but only cached players contribute to either group.
    let mut cached = HashSet::new();
    for (&id, member) in &mut claim.members {
        if let Some(player) = state.player_state.get(&id) {
            cached.insert(id);
            claim.time_signed_in += player.time_signed_in as u64;
            if player.signed_in {
                member.online_state = OnlineState::Online;
            }
        }
    }

    let mut buildings = HashMap::new();
    for building in &claim.building_states {
        let id = building.building_description_id;
        let desc = state.building_desc.get(&i64::from(id));
        if desc.as_ref().is_some_and(|desc| {
            is_excluded_building_inventory(desc.functions.iter().map(|f| f.function_type))
        }) {
            continue;
        }
        let name = state
            .building_nickname_state
            .get(&building.entity_id)
            .map(|nickname| nickname.nickname.clone())
            .or_else(|| desc.map(|desc| desc.name.clone()));
        buildings.insert(building.entity_id, (id, name));
    }

    let db = &state.conn;
    let (members, storage, tasks) = tokio::join!(
        inventories(db, claim.members.keys().copied().collect()),
        inventories(db, buildings.keys().copied().collect()),
        async {
            if cached.is_empty() {
                return Ok(Vec::new());
            }
            Query::get_traveler_task_state_by_player_entity_ids(
                db,
                cached.iter().copied().collect(),
            )
            .await
        },
    );
    let members = members.map_err(|err| {
        tracing::error!("Error loading claim member inventories: {err}");
        (StatusCode::INTERNAL_SERVER_ERROR, "Unexpected error")
    })?;
    let descriptions = state.catalog.snapshot();
    let groups = member_groups(
        &descriptions,
        &mut claim.members,
        &cached,
        &members,
        tasks.as_deref().unwrap_or_default(),
    );
    for (key, group) in groups {
        let (totals, locations) = group.standard.finish();
        claim.inventorys.insert(key.into(), totals);
        claim.inventory_locations.insert(key.into(), locations);
        let (tools, locations) = group.tools.finish();
        claim.tool_inventorys.insert(key.into(), tools);
        claim.tool_inventory_locations.insert(key.into(), locations);
        if tasks.is_ok() {
            claim.traveler_tasks.insert(key.into(), group.tasks);
        }
    }

    if let Ok(storage) = storage {
        let mut group = InventoryGroup::default();
        for row in &storage {
            if let Some((id, name)) = buildings.get(&row.owner_entity_id) {
                group.add(&descriptions, row, Owner::Building(*id, name.as_deref()));
            }
        }
        let (totals, locations) = group.finish();
        claim.inventorys.insert("buildings".into(), totals);
        claim
            .inventory_locations
            .insert("buildings".into(), locations);
    }
    Ok(())
}

#[derive(Default)]
struct PlayerGroup {
    standard: InventoryGroup,
    tools: InventoryGroup,
    tasks: HashMap<i32, Vec<i64>>,
}

fn member_groups(
    descriptions: &Descriptions,
    members: &mut HashMap<i64, ClaimDescriptionStateMember>,
    cached: &HashSet<i64>,
    rows: &[inventory::Model],
    tasks: &[traveler_task_state::Model],
) -> [(&'static str, PlayerGroup); 2] {
    let mut online = PlayerGroup::default();
    let mut offline = PlayerGroup::default();
    let mut belts = HashMap::new();

    for row in rows {
        let id = row.owner_entity_id;
        let Some(member) = members.get(&id) else {
            continue;
        };
        let tool = row.inventory_index == 1;
        if tool {
            // The bulk query is unordered. Display the lowest ID, count all belts.
            let belt = belts.entry(id).or_insert(row);
            if row.entity_id < belt.entity_id {
                *belt = row;
            }
        }
        if !cached.contains(&id) {
            continue;
        }
        let group = match member.online_state {
            OnlineState::Online => &mut online,
            OnlineState::Offline => &mut offline,
        };
        let target = if tool {
            &mut group.tools
        } else {
            &mut group.standard
        };
        target.add(descriptions, row, Owner::Player(&member.user_name));
    }

    for (id, belt) in belts {
        let member = members.get_mut(&id).unwrap();
        member.inventory = Some(ResolvedInventory {
            entity_id: belt.entity_id,
            region: belt.region,
            pockets: belt
                .pockets
                .iter()
                .map(|pocket| resolve_pocket(pocket, descriptions))
                .collect(),
            inventory_index: belt.inventory_index,
            cargo_index: belt.cargo_index,
            owner_entity_id: belt.owner_entity_id,
            player_owner_entity_id: belt.player_owner_entity_id,
            nickname: None,
            claim: None,
        });
    }

    for task in tasks {
        let Some(member) = members.get(&task.player_entity_id) else {
            continue;
        };
        let group = match member.online_state {
            OnlineState::Online => &mut online,
            OnlineState::Offline => &mut offline,
        };
        let players = group.tasks.entry(task.task_id).or_default();
        if !task.completed {
            players.push(task.player_entity_id);
        }
    }
    [("players", online), ("players_offline", offline)]
}

enum Owner<'a> {
    Player(&'a str),
    Building(i32, Option<&'a str>),
}

struct ItemTotal {
    total: ExpendedRefrence,
    locations: Vec<InventoryLocationEntry>,
}

#[derive(Default)]
struct InventoryGroup {
    items: HashMap<(i32, ItemType), ItemTotal>,
}

impl InventoryGroup {
    fn add(&mut self, descriptions: &Descriptions, row: &inventory::Model, owner: Owner<'_>) {
        for pocket in &row.pockets {
            let Some(stack) = &pocket.contents else {
                continue;
            };
            let entry = match self.items.entry((stack.item_id, stack.item_type.clone())) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    // Resolve once per group and retain the first stack's durability.
                    let Some(mut total) = resolve_contents(stack, descriptions) else {
                        continue;
                    };
                    total.quantity = 0;
                    entry.insert(ItemTotal {
                        total,
                        locations: Vec::new(),
                    })
                }
            };
            entry.total.quantity += stack.quantity;

            // Each inventory row is visited once, so only its last location can match.
            if let Some(last) = entry.locations.last_mut()
                && last.inventory_entity_id == row.entity_id
            {
                last.quantity += stack.quantity;
                continue;
            }
            let (owner_type, owner_name, building_name, building_description_id) = match owner {
                Owner::Player(name) => (
                    InventoryOwnerType::Player,
                    Some(name.to_owned()),
                    None,
                    None,
                ),
                Owner::Building(id, name) => (
                    InventoryOwnerType::Building,
                    None,
                    name.map(str::to_owned),
                    Some(id),
                ),
            };
            entry.locations.push(InventoryLocationEntry {
                inventory_entity_id: row.entity_id,
                owner_entity_id: row.owner_entity_id,
                player_owner_entity_id: row.player_owner_entity_id,
                inventory_index: row.inventory_index,
                cargo_index: row.cargo_index,
                owner_type,
                owner_name,
                building_name,
                building_description_id,
                quantity: stack.quantity,
            });
        }
    }

    fn finish(self) -> (Vec<ExpendedRefrence>, Vec<InventoryItemLocation>) {
        let mut totals = Vec::with_capacity(self.items.len());
        let mut locations = Vec::with_capacity(self.items.len());
        for ItemTotal {
            total,
            locations: mut entries,
        } in self.items.into_values()
        {
            entries.sort_by_key(|location| Reverse(location.quantity));
            locations.push(InventoryItemLocation {
                item_id: total.item_id,
                item: total.item.clone(),
                item_type: total.item_type.clone(),
                durability: total.durability,
                locations: entries,
            });
            totals.push(total);
        }
        totals.sort_by_key(|total| {
            let tier = match &total.item {
                ItemExpended::Item(item) => item.tier,
                ItemExpended::Cargo(cargo) => cargo.tier,
            };
            Reverse((tier, total.quantity))
        });
        (totals, locations)
    }
}
