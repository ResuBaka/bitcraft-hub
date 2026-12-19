pub(crate) mod bitcraft;
#[cfg(test)]
mod db_row;
mod owner;
mod snapshot_compare;
mod snapshot_write;
mod stats;

use crate::catalog::Descriptions;
use crate::{AppRouter, AppState};
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveTime, TimeDelta, TimeZone, Utc};
use entity::inventory::{
    ExpendedRefrence, ItemExpended, ItemSlotResolved, ItemType, ResolvedInventory,
};
use entity::{inventory, inventory_changelog};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use service::Query as QueryCore;
use std::fs::File;
use std::sync::Arc;
use tracing::error;
use ts_rs::TS;

pub(crate) fn get_routes() -> AppRouter {
    Router::new()
        .route(
            "/inventorys/changes/{id}",
            axum_codec::routing::get(read_inventory_changes).into(),
        )
        .route(
            "/api/bitcraft/inventorys/changes/{id}",
            axum_codec::routing::get(read_inventory_changes).into(),
        )
        .route(
            "/api/bitcraft/inventorys/owner_entity_id/{id}",
            axum_codec::routing::get(find_inventory_by_owner_entity_id).into(),
        )
        .route(
            "/inventory/{id}",
            axum_codec::routing::get(find_inventory_by_id).into(),
        )
        .route(
            "/inventory/all_inventory_stats",
            axum_codec::routing::get(stats::all_inventory_stats).into(),
        )
}

#[derive(Deserialize)]
pub(crate) struct InventoryChangesParams {
    pub start_day: Option<String>,
    pub end_day: Option<String>,
    pub item_id: Option<Vec<i32>>,
    pub item_type: Option<Vec<inventory_changelog::ItemType>>,
    pub user_id: Option<i64>,
}

type InventoryChangesResult<T> = Result<T, (StatusCode, &'static str)>;
type InventoryItemFilter = (i32, inventory_changelog::ItemType);

impl InventoryChangesParams {
    pub(crate) fn parsed_day_range(
        &self,
    ) -> InventoryChangesResult<(DateTime<Utc>, DateTime<Utc>)> {
        let start_day = parse_day_with_offset(self.start_day.as_deref())?;
        let end_day = parse_day_with_offset(self.end_day.as_deref())?;
        let today = (Utc::now().date_naive(), FixedOffset::east_opt(0).unwrap());
        let start_day = start_day.or(end_day).unwrap_or(today);
        let end_day = end_day.unwrap_or(start_day);

        if start_day.0 > end_day.0 {
            return Err((StatusCode::BAD_REQUEST, "Invalid day range"));
        }

        let start_time = start_day
            .1
            .from_local_datetime(&start_day.0.and_time(NaiveTime::MIN))
            .single()
            .ok_or((StatusCode::BAD_REQUEST, "Invalid day format"))?
            .with_timezone(&Utc);
        let end_time = end_day
            .1
            .from_local_datetime(&end_day.0.and_time(NaiveTime::MIN))
            .single()
            .ok_or((StatusCode::BAD_REQUEST, "Invalid day format"))?
            + TimeDelta::days(1);

        Ok((start_time, end_time.with_timezone(&Utc)))
    }

    pub(crate) fn item_filters(&self) -> InventoryChangesResult<Option<Vec<InventoryItemFilter>>> {
        if self.item_id.is_none() || self.item_type.is_none() {
            return Ok(None);
        };

        let itms_ids = self.item_id.clone().unwrap();
        let item_types = self.item_type.clone().unwrap();

        if itms_ids.len() != item_types.len() {
            return Err((StatusCode::BAD_REQUEST, "Invalid item filter"));
        }

        Ok(Some(
            itms_ids
                .iter()
                .copied()
                .zip(item_types.iter().cloned())
                .collect(),
        ))
    }
}

fn parse_day_with_offset(
    day: Option<&str>,
) -> Result<Option<(NaiveDate, FixedOffset)>, (StatusCode, &'static str)> {
    let Some(day) = day.map(str::trim).filter(|day| !day.is_empty()) else {
        return Ok(None);
    };

    if let Ok(date) = NaiveDate::parse_from_str(day, "%Y-%m-%d") {
        return Ok(Some((date, FixedOffset::east_opt(0).unwrap())));
    }

    if day.len() < 11 {
        return Err((StatusCode::BAD_REQUEST, "Invalid day format"));
    }

    let day_with_midnight = if let Some(day) = day.strip_suffix('Z') {
        format!("{day}T00:00:00Z")
    } else {
        let offset_start = day[10..]
            .find(['+', '-', ' '])
            .map(|offset_start| offset_start + 10)
            .ok_or((StatusCode::BAD_REQUEST, "Invalid day format"))?;
        let offset = day[offset_start..].trim_start();
        let offset = if day[offset_start..].starts_with(' ') && !offset.starts_with(['+', '-']) {
            format!("+{offset}")
        } else {
            offset.to_string()
        };

        format!("{}T00:00:00{}", &day[..offset_start], offset)
    };

    DateTime::parse_from_rfc3339(&day_with_midnight)
        .map(|date_time| Some((date_time.date_naive(), *date_time.offset())))
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid day format"))
}

pub(crate) async fn read_inventory_changes(
    state: State<AppState>,
    Path(id): Path<i64>,
    axum_extra::extract::Query(params): axum_extra::extract::Query<InventoryChangesParams>,
) -> Result<axum_codec::Codec<Vec<inventory_changelog::Model>>, (StatusCode, &'static str)> {
    let (start_time, end_time) = params.parsed_day_range()?;
    let item_filters = params.item_filters()?;

    let (inventory_changes, _num_pages) = QueryCore::find_inventory_changes_by_entity_ids(
        &state.conn,
        vec![id],
        20,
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

pub(crate) async fn find_inventory_by_id(
    state: State<AppState>,
    Path(id): Path<i64>,
) -> Result<axum_codec::Codec<inventory::Model>, (StatusCode, &'static str)> {
    let inventory = QueryCore::find_inventory_by_id(&state.conn, id)
        .await
        .map_err(|e| {
            error!("Error: {e:?}");

            (StatusCode::INTERNAL_SERVER_ERROR, "Unexpected error")
        })?;

    match inventory {
        Some(inventory) => Ok(axum_codec::Codec(inventory)),
        None => Err((StatusCode::NOT_FOUND, "Inventory not found")),
    }
}

#[derive(Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct InventorysResponse {
    inventorys: Vec<ResolvedInventory>,
    total: i64,
    page: i64,
    #[serde(rename = "perPage")]
    per_page: i64,
}

pub(crate) async fn find_inventory_by_owner_entity_id(
    state: State<AppState>,
    Path(id): Path<i64>,
) -> Result<axum_codec::Codec<InventorysResponse>, (StatusCode, &'static str)> {
    let player = state.player_state.get(&id).map(|p| p.entity_id);
    let resolved_inventory = owner::load(&state, &state.conn, id, player)
        .await
        .map_err(|e| {
            error!("Error: {e:?}");
            (StatusCode::INTERNAL_SERVER_ERROR, "Unexpected error")
        })?;
    let inventory_len = resolved_inventory.len();
    Ok(axum_codec::Codec(InventorysResponse {
        inventorys: resolved_inventory,
        total: inventory_len as i64,
        page: 1,
        per_page: 24,
    }))
}

fn bank_inventory_name(inventory: &inventory::Model) -> Option<&'static str> {
    // Starter-town bank storage belongs to the player, not to a specific bank building.
    (inventory.owner_entity_id == 0 && inventory.player_owner_entity_id != 0)
        .then_some("Starter Town Bank")
}

#[allow(dead_code)]
pub(crate) async fn load_inventory_state_from_file(
    storage_path: &std::path::Path,
) -> anyhow::Result<Vec<inventory::Model>> {
    let item_file = File::open(storage_path.join("State/InventoryState.json"))?;
    let inventory: Value = serde_json::from_reader(&item_file)?;
    let inventory: Vec<inventory::Model> =
        serde_json::from_value(inventory.get(0).unwrap().get("rows").unwrap().clone())?;

    Ok(inventory)
}

pub(crate) fn resolve_pocket(
    pocket: &inventory::Pocket,
    descriptions: &Descriptions,
) -> ItemSlotResolved {
    ItemSlotResolved {
        volume: pocket.volume as i64,
        contents: pocket
            .contents
            .as_ref()
            .and_then(|stack| resolve_contents(stack, descriptions)),
        locked: pocket.locked,
    }
}

pub(crate) fn resolve_contents(
    stack: &inventory::ItemStack,
    descriptions: &Descriptions,
) -> Option<ExpendedRefrence> {
    let item = match stack.item_type {
        ItemType::Item => ItemExpended::Item(Arc::clone(descriptions.items.get(&stack.item_id)?)),
        ItemType::Cargo => ItemExpended::Cargo(Arc::clone(descriptions.cargo.get(&stack.item_id)?)),
    };
    Some(ExpendedRefrence {
        item_id: stack.item_id,
        item,
        quantity: stack.quantity,
        item_type: stack.item_type.clone(),
        durability: stack.durability,
    })
}

/// Skip incomplete resolution rather than presenting missing descriptions as
/// empty pockets. Raw inventory persistence is independent of this result.
pub(crate) fn resolve_pockets_for_sync(
    pockets: &[inventory::Pocket],
    descriptions: &Descriptions,
) -> Option<Vec<ItemSlotResolved>> {
    if descriptions.items.is_empty() || descriptions.cargo.is_empty() {
        return None;
    }
    pockets
        .iter()
        .map(|pocket| {
            let slot = resolve_pocket(pocket, descriptions);
            (pocket.contents.is_none() || slot.contents.is_some()).then_some(slot)
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod resolution_tests {
    use super::*;
    use crate::catalog::Catalog;
    use entity::{cargo_desc, item_desc};

    #[test]
    fn bank_name_requires_a_player_owner_and_no_entity_owner() {
        let mut inventory = inventory::Model {
            entity_id: 1_008_806_316_831_171_667,
            pockets: vec![],
            inventory_index: 0,
            cargo_index: 64,
            owner_entity_id: 0,
            player_owner_entity_id: 100,
            region: 14,
        };
        assert_eq!(bank_inventory_name(&inventory), Some("Starter Town Bank"));

        inventory.owner_entity_id = 200;
        assert_eq!(bank_inventory_name(&inventory), None);

        inventory.owner_entity_id = 0;
        inventory.player_owner_entity_id = 0;
        assert_eq!(bank_inventory_name(&inventory), None);
    }

    #[test]
    fn inventory_snapshots_share_descriptions_and_preserve_wire_shapes() {
        #[derive(Serialize, TS)]
        #[serde(untagged)]
        #[ts(rename = "ItemExpended")]
        enum LegacyItemExpended {
            Item(item_desc::Model),
            Cargo(cargo_desc::Model),
        }
        let config = ts_rs::Config::default();
        assert_eq!(
            ItemExpended::decl(&config),
            LegacyItemExpended::decl(&config)
        );
        let catalog = Catalog::default();
        catalog.upsert_item(item_description());
        catalog.upsert_cargo(cargo_description());
        let pockets = [
            pocket(1, ItemType::Item),
            pocket(1, ItemType::Item),
            pocket(2, ItemType::Cargo),
        ];
        let first = resolve_pockets_for_sync(&pockets, &catalog.snapshot()).unwrap();
        let next = resolve_pockets_for_sync(&pockets, &catalog.snapshot()).unwrap();
        let item_arc = |slots: &[ItemSlotResolved], index: usize| match &slots[index]
            .contents
            .as_ref()
            .unwrap()
            .item
        {
            ItemExpended::Item(value) => Arc::clone(value),
            _ => panic!("expected item"),
        };
        assert!(Arc::ptr_eq(&item_arc(&first, 0), &item_arc(&first, 1)));
        assert!(Arc::ptr_eq(&item_arc(&first, 0), &item_arc(&next, 0)));
        let cloned = first.clone();
        assert!(Arc::ptr_eq(&item_arc(&first, 0), &item_arc(&cloned, 0)));
        for slot in &first {
            let content = slot.contents.as_ref().unwrap();
            let legacy = match content.item_type {
                ItemType::Item => LegacyItemExpended::Item(item_description()),
                ItemType::Cargo => LegacyItemExpended::Cargo(cargo_description()),
            };
            assert_eq!(
                serde_json::to_value(&content.item).unwrap(),
                serde_json::to_value(&legacy).unwrap()
            );
            let owned_bytes = axum_codec::Codec(content.item.clone())
                .to_msgpack()
                .unwrap();
            assert_eq!(
                owned_bytes,
                axum_codec::Codec(&legacy).to_msgpack().unwrap()
            );
        }
        catalog.upsert_item(item_desc::Model {
            name: "new item".into(),
            ..item_description()
        });
        catalog.upsert_cargo(cargo_desc::Model {
            name: "new cargo".into(),
            ..cargo_description()
        });
        let updated = resolve_pockets_for_sync(&pockets, &catalog.snapshot()).unwrap();
        assert_eq!(item_arc(&updated, 0).name, "new item");
        assert_eq!(item_arc(&first, 0).name, "Item");
        assert!(
            matches!(&updated[2].contents.as_ref().unwrap().item, ItemExpended::Cargo(value) if value.name == "new cargo")
        );
        catalog.remove_item(1);
        catalog.upsert_item(item_desc::Model {
            id: 99,
            ..item_description()
        }); // Leave the source nonempty.
        assert!(resolve_pockets_for_sync(&pockets, &catalog.snapshot()).is_none());
        catalog.upsert_item(item_description());
        catalog.remove_cargo(2);
        catalog.upsert_cargo(cargo_desc::Model {
            id: 99,
            ..cargo_description()
        });
        assert!(resolve_pockets_for_sync(&pockets, &catalog.snapshot()).is_none());
    }

    pub(crate) fn item_description() -> item_desc::Model {
        item_desc::Model {
            id: 1,
            name: "Item".to_string(),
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
        }
    }

    pub(crate) fn cargo_description() -> cargo_desc::Model {
        cargo_desc::Model {
            id: 2,
            name: "Cargo".to_string(),
            description: String::new(),
            volume: 1,
            secondary_knowledge_id: 0,
            model_asset_name: String::new(),
            icon_asset_name: String::new(),
            carried_model_asset_name: String::new(),
            pick_up_animation_start: String::new(),
            pick_up_animation_end: String::new(),
            drop_animation_start: String::new(),
            drop_animation_end: String::new(),
            pick_up_time: 0.0,
            place_time: 0.0,
            animator_state: String::new(),
            movement_modifier: 1.0,
            blocks_path: false,
            on_destroy_yield_cargos: vec![],
            despawn_time: 0.0,
            tier: 1,
            tag: String::new(),
            rarity: entity::shared::JsonRarity::Common,
            not_pickupable: false,
        }
    }

    fn pocket(item_id: i32, item_type: ItemType) -> inventory::Pocket {
        inventory::Pocket {
            volume: 20,
            contents: Some(inventory::ItemStack {
                item_id,
                quantity: 3,
                item_type,
                durability: Some(75),
            }),
            locked: true,
        }
    }

    #[test]
    fn missing_descriptions_return_none_without_panicking() {
        let catalog = Catalog::default();
        for pocket in [pocket(1, ItemType::Item), pocket(2, ItemType::Cargo)] {
            assert!(
                resolve_contents(pocket.contents.as_ref().unwrap(), &catalog.snapshot()).is_none()
            );
            assert!(
                resolve_pocket(&pocket, &catalog.snapshot())
                    .contents
                    .is_none()
            );
        }
    }

    #[test]
    fn sync_skips_resolution_until_both_description_caches_are_available() {
        let catalog = Catalog::default();
        let pockets = [pocket(1, ItemType::Item)];
        assert!(resolve_pockets_for_sync(&pockets, &catalog.snapshot()).is_none());
        catalog.upsert_item(item_description());
        assert!(resolve_pockets_for_sync(&pockets, &catalog.snapshot()).is_none());
        catalog.upsert_cargo(cargo_description());
        catalog.remove_item(1);
        assert!(resolve_pockets_for_sync(&pockets, &catalog.snapshot()).is_none());
        catalog.upsert_item(item_description());
        assert!(resolve_pockets_for_sync(&pockets, &catalog.snapshot()).is_some());
    }

    #[test]
    fn sync_skips_whole_notification_if_any_description_is_missing() {
        let catalog = Catalog::default();
        catalog.upsert_item(item_description());
        catalog.upsert_cargo(cargo_description());
        for missing_type in [ItemType::Item, ItemType::Cargo] {
            let pockets = [pocket(1, ItemType::Item), pocket(999, missing_type)];
            assert!(resolve_pockets_for_sync(&pockets, &catalog.snapshot()).is_none());
        }
    }

    #[test]
    fn sync_preserves_item_cargo_and_empty_pocket_contents() {
        let catalog = Catalog::default();
        catalog.upsert_item(item_description());
        catalog.upsert_cargo(cargo_description());
        let pockets = [
            pocket(1, ItemType::Item),
            pocket(2, ItemType::Cargo),
            inventory::Pocket {
                volume: 5,
                contents: None,
                locked: false,
            },
        ];
        let resolved = resolve_pockets_for_sync(&pockets, &catalog.snapshot()).unwrap();
        assert_eq!(resolved.len(), 3);
        for (pocket, resolved) in pockets.iter().zip(&resolved) {
            assert_eq!(*resolved, resolve_pocket(pocket, &catalog.snapshot()));
            assert_eq!(resolved.volume, pocket.volume as i64);
            assert_eq!(resolved.locked, pocket.locked);
        }
        let item = resolved[0].contents.as_ref().unwrap();
        assert!(matches!(&item.item, ItemExpended::Item(desc) if desc.id == 1));
        assert_eq!(item.quantity, 3);
        assert_eq!(item.durability, Some(75));
        assert!(
            matches!(&resolved[1].contents.as_ref().unwrap().item, ItemExpended::Cargo(desc) if desc.id == 2)
        );
        assert!(resolved[2].contents.is_none());
    }
}
