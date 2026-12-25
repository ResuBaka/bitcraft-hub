use crate::AppState;
use crate::catalog::Descriptions;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use entity::inventory::ItemType;
use entity::shared::{JsonRarity, Region};
use game_module::module_bindings::{
    CsvStatEntry, DbConnection, EquipmentPresetState, EquipmentPresetStateTableAccess,
    EquipmentSlot, EquipmentSlotType, EquipmentState, EquipmentStateTableAccess,
    ItemType as GameItemType,
};
use parking_lot::RwLock;
use serde::Serialize;
use spacetimedb_sdk::{Event, Table, TableWithPrimaryKey};
use std::collections::HashMap;
use std::sync::Arc;
use ts_rs::TS;

// Keep the full i32 ID range without reserving an ID for empty slots.
#[derive(Clone, Copy, Debug, PartialEq)]
enum CachedSlot {
    Empty(EquipmentSlotType),
    Equipped {
        primary: EquipmentSlotType,
        item_id: i32,
        item_type: GameItemType,
    },
}

fn cache_slots(slots: &[EquipmentSlot]) -> Box<[CachedSlot]> {
    let mut visible = Vec::with_capacity(slots.len());
    for slot in slots {
        if slot.primary == EquipmentSlotType::None {
            continue;
        }
        visible.push(match &slot.item {
            None => CachedSlot::Empty(slot.primary),
            Some(item) => CachedSlot::Equipped {
                primary: slot.primary,
                item_id: item.item_id,
                item_type: item.item_type,
            },
        });
    }
    visible.into_boxed_slice()
}

#[derive(Clone)]
struct CachedPreset {
    index: i32,
    active: bool,
    slots: Box<[CachedSlot]>,
}

#[derive(Default)]
struct RegionEquipment {
    ready: bool,
    players: HashMap<u64, Box<[CachedSlot]>>,
    presets_ready: bool,
    presets: HashMap<u64, HashMap<u64, CachedPreset>>,
}

impl RegionEquipment {
    fn save_preset(&mut self, row: &EquipmentPresetState) {
        self.presets
            .entry(row.player_entity_id)
            .or_default()
            .insert(
                row.entity_id,
                CachedPreset {
                    index: row.index,
                    active: row.active,
                    slots: cache_slots(&row.equipment_slots),
                },
            );
    }

    fn remove_preset(&mut self, row: &EquipmentPresetState) {
        if let std::collections::hash_map::Entry::Occupied(mut player) =
            self.presets.entry(row.player_entity_id)
        {
            player.get_mut().remove(&row.entity_id);
            if player.get().is_empty() {
                player.remove();
            }
        }
    }
}

struct EquipmentSnapshot {
    slots: Box<[CachedSlot]>,
    presets: Option<Vec<(u64, CachedPreset)>>,
}

type ItemStats = HashMap<i32, Arc<[PlayerEquipmentStat]>>;

#[derive(Default)]
struct EquipmentMetadata {
    published: Arc<ItemStats>,
    loading: Option<ItemStats>,
}

#[derive(Default)]
pub(crate) struct PlayerEquipment {
    regions: RwLock<foldhash::HashMap<Region, Arc<RegionCache>>>,
    item_stats: RwLock<EquipmentMetadata>,
}

impl PlayerEquipment {
    pub(crate) fn begin_global_metadata(&self) {
        self.item_stats.write().loading = Some(ItemStats::new());
    }

    pub(crate) fn finish_global_metadata(&self) {
        let mut metadata = self.item_stats.write();
        if let Some(stats) = metadata.loading.take() {
            let previous = std::mem::replace(&mut metadata.published, Arc::new(stats));
            drop(metadata);
            drop(previous);
        }
    }

    fn stats_snapshot(&self) -> Arc<ItemStats> {
        Arc::clone(&self.item_stats.read().published)
    }

    pub(crate) fn global_item_stats(&self, key: i32, stats: Option<Vec<CsvStatEntry>>) {
        // Convert once per metadata change, not once per slot and preset read.
        let stats = stats.map(|entries| {
            entries
                .into_iter()
                .filter(|entry| entry.value.is_finite())
                .map(|entry| PlayerEquipmentStat {
                    stat: format!("{:?}", entry.id),
                    value: entry.value,
                    is_pct: entry.is_pct,
                })
                .collect::<Arc<[_]>>()
        });
        let mut metadata = self.item_stats.write();
        let rows = match &mut metadata.loading {
            Some(loading) => loading,
            None => Arc::make_mut(&mut metadata.published),
        };
        if let Some(stats) = stats {
            rows.insert(key, stats);
        } else {
            rows.remove(&key);
        }
    }

    fn reset(&self, region: Region) -> Arc<RegionCache> {
        let cache = Arc::new(RegionCache::default());
        self.regions.write().insert(region, Arc::clone(&cache));
        cache
    }

    fn region(&self, region: Region) -> Option<Arc<RegionCache>> {
        self.regions.read().get(&region).cloned()
    }

    pub(crate) fn ready(&self, region: Region) {
        if let Some(cache) = self.region(region) {
            cache.data.write().ready = true;
        }
    }

    pub(crate) fn invalidate(&self, region: Region) {
        self.regions.write().remove(&region);
    }

    fn snapshot(&self, region: Region, id: u64) -> Option<EquipmentSnapshot> {
        let cache = self.region(region)?;
        let region = cache.data.read();
        region.ready.then(|| EquipmentSnapshot {
            slots: region.players.get(&id).cloned().unwrap_or_default(),
            presets: region.presets_ready.then(|| {
                let mut presets: Vec<_> = region
                    .presets
                    .get(&id)
                    .into_iter()
                    .flatten()
                    .map(|(&id, row)| (id, row.clone()))
                    .collect();
                presets.sort_unstable_by_key(|(id, row)| (row.index, *id));
                presets
            }),
        })
    }
}

// Each connection writes directly to its own region. A stale callback after
// invalidation can only reach the old connection's detached equipment.
#[derive(Default)]
struct RegionCache {
    data: RwLock<RegionEquipment>,
}

impl RegionCache {
    fn upsert(&self, row: &EquipmentState) {
        let slots = cache_slots(&row.equipment_slots);
        self.data.write().players.insert(row.entity_id, slots);
    }

    fn remove(&self, id: u64) {
        self.data.write().players.remove(&id);
    }
}

pub(crate) fn listen(ctx: &DbConnection, region: Region, state: &AppState) {
    let cache = state.player_equipment.reset(region);
    let table = ctx.db.equipment_state();
    let initial = cache.clone();
    table.on_initial_owned(move |_, rows| {
        initial.data.write().players.extend(
            rows.into_iter()
                .map(|row| (row.entity_id, cache_slots(&row.equipment_slots))),
        );
    });
    let inserted = cache.clone();
    table.on_insert(move |ctx, row| {
        if !matches!(ctx.event, Event::SubscribeApplied) {
            inserted.upsert(row);
        }
    });
    let updated = cache.clone();
    table.on_update(move |_, _, row| updated.upsert(row));
    table.on_delete(move |_, row| cache.remove(row.entity_id));
}

pub(super) async fn tool_powers(
    State(state): State<AppState>,
) -> axum_codec::Codec<HashMap<i32, i32>> {
    axum_codec::Codec(state.player_stats.max_tool_powers())
}

pub(crate) fn subscribe_presets(
    ctx: &DbConnection,
    region: Region,
    state: &AppState,
    optional: &mut crate::websocket::OptionalSubscriptions,
) {
    let Some(cache) = state.player_equipment.region(region) else {
        return;
    };
    let table = ctx.db.equipment_preset_state();
    let initial = cache.clone();
    table.on_initial_owned(move |_, rows| {
        let mut equipment = initial.data.write();
        for row in rows {
            equipment.save_preset(&row);
        }
    });
    let inserted = cache.clone();
    table.on_insert(move |ctx, row| {
        if !matches!(ctx.event, Event::SubscribeApplied) {
            inserted.data.write().save_preset(row);
        }
    });
    let updated = cache.clone();
    table.on_update(move |_, old, row| {
        let mut equipment = updated.data.write();
        if old.player_entity_id != row.player_entity_id {
            equipment.remove_preset(old);
        }
        equipment.save_preset(row);
    });
    let deleted = cache.clone();
    table.on_delete(move |_, row| deleted.data.write().remove_preset(row));
    let applied = cache.clone();
    optional.subscribe(
        ctx,
        region,
        "equipment_presets",
        ["SELECT * FROM equipment_preset_state"],
        move || applied.data.write().presets_ready = true,
        move |err| {
            let mut equipment = cache.data.write();
            equipment.presets_ready = false;
            equipment.presets.clear();
            drop(equipment);
            tracing::warn!(region, "Equipment presets subscription failed: {err}");
        },
    );
}

#[derive(Serialize, TS)]
#[ts(export)]
pub(super) struct PlayerEquipmentResponse {
    slots: Vec<PlayerEquipmentSlot>,
    presets: Option<Vec<PlayerEquipmentPreset>>,
}

#[derive(Serialize, TS)]
#[ts(export)]
struct PlayerEquipmentPreset {
    id: String,
    index: i32,
    active: bool,
    slots: Vec<PlayerEquipmentSlot>,
}

#[derive(Serialize, TS)]
#[ts(export)]
pub(crate) struct PlayerEquipmentSlot {
    slot_type: String,
    item: Option<PlayerEquipmentItem>,
}

#[derive(Serialize, TS)]
#[ts(export)]
struct PlayerEquipmentItem {
    item_id: i32,
    item_type: ItemType,
    name: Option<String>,
    icon_asset_name: Option<String>,
    tier: Option<i32>,
    rarity: Option<JsonRarity>,
    stats: Option<Arc<[PlayerEquipmentStat]>>,
}

#[derive(Serialize, TS)]
#[ts(export)]
struct PlayerEquipmentStat {
    stat: String,
    value: f32,
    is_pct: bool,
}

fn resolve_slots(
    item_stats: &ItemStats,
    descriptions: &Descriptions,
    slots: &[CachedSlot],
) -> Vec<PlayerEquipmentSlot> {
    slots
        .iter()
        .map(|&slot| {
            let (primary, item) = match slot {
                CachedSlot::Empty(primary) => (primary, None),
                CachedSlot::Equipped {
                    primary,
                    item_id,
                    item_type,
                } => (
                    primary,
                    Some(resolve_item(item_stats, descriptions, item_id, item_type)),
                ),
            };
            PlayerEquipmentSlot {
                slot_type: format!("{primary:?}"),
                item,
            }
        })
        .collect()
}

fn resolve_item(
    item_stats: &ItemStats,
    descriptions: &Descriptions,
    id: i32,
    kind: GameItemType,
) -> PlayerEquipmentItem {
    let (item_type, details) = match kind {
        GameItemType::Item => (
            ItemType::Item,
            descriptions.items.get(&id).map(|desc| {
                (
                    desc.name.clone(),
                    desc.icon_asset_name.clone(),
                    desc.tier,
                    desc.rarity.clone(),
                )
            }),
        ),
        GameItemType::Cargo => (
            ItemType::Cargo,
            descriptions.cargo.get(&id).map(|desc| {
                (
                    desc.name.clone(),
                    desc.icon_asset_name.clone(),
                    desc.tier,
                    desc.rarity.clone(),
                )
            }),
        ),
    };
    let (name, icon_asset_name, tier, rarity) = details
        .map(|(name, icon, tier, rarity)| (Some(name), Some(icon), Some(tier), Some(rarity)))
        .unwrap_or_default();
    let stats = if kind == GameItemType::Item {
        item_stats.get(&id).cloned()
    } else {
        None
    };
    PlayerEquipmentItem {
        item_id: id,
        item_type,
        name,
        icon_asset_name,
        tier,
        rarity,
        stats,
    }
}

pub(super) async fn player_equipment(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<axum_codec::Codec<PlayerEquipmentResponse>, (StatusCode, &'static str)> {
    let region = state
        .player_state
        .get(&id)
        .map(|player| player.region)
        .ok_or((StatusCode::NOT_FOUND, "Player not found"))?;
    let snapshot = state.player_equipment.snapshot(region, id as u64).ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Player equipment is not available",
    ))?;
    let descriptions = state.catalog.snapshot();
    let item_stats = state.player_equipment.stats_snapshot();
    Ok(axum_codec::Codec(PlayerEquipmentResponse {
        slots: resolve_slots(&item_stats, &descriptions, &snapshot.slots),
        presets: snapshot.presets.map(|presets| {
            presets
                .into_iter()
                .map(|(id, row)| PlayerEquipmentPreset {
                    id: id.to_string(),
                    index: row.index,
                    active: row.active,
                    slots: resolve_slots(&item_stats, &descriptions, &row.slots),
                })
                .collect()
        }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use game_module::module_bindings::{CharacterStatType, ItemStack};

    #[test]
    fn cached_slots_and_presets_are_compact() {
        assert!(size_of::<CachedSlot>() <= 8);
        assert!(size_of::<CachedSlot>() * 2 <= size_of::<EquipmentSlot>());
        assert!(size_of::<CachedPreset>() < size_of::<EquipmentPresetState>());
    }

    fn occupied(
        primary: EquipmentSlotType,
        item_id: i32,
        item_type: GameItemType,
    ) -> EquipmentSlot {
        EquipmentSlot {
            primary,
            item: Some(ItemStack {
                item_id,
                item_type,
                quantity: 3,
                durability: Some(12),
            }),
        }
    }

    #[test]
    fn snapshots_distinguish_missing_rows_from_unsynced_regions() {
        let cache = PlayerEquipment::default();
        let writer = cache.reset(1);
        let mut row = EquipmentState {
            entity_id: 42,
            equipment_slots: vec![EquipmentSlot {
                primary: EquipmentSlotType::MainHand,
                item: None,
            }],
        };
        writer.upsert(&row);
        assert!(cache.snapshot(1, 42).is_none());
        cache.ready(1);
        let initial = cache.snapshot(1, 42).unwrap();
        assert!(cache.snapshot(2, 42).is_none());

        row.equipment_slots[0].primary = EquipmentSlotType::OffHand;
        writer.upsert(&row);
        assert_eq!(
            &*initial.slots,
            &[CachedSlot::Empty(EquipmentSlotType::MainHand)]
        );
        assert_eq!(
            &*cache.snapshot(1, 42).unwrap().slots,
            &[CachedSlot::Empty(EquipmentSlotType::OffHand)]
        );
        writer.remove(42);
        assert!(cache.snapshot(1, 42).unwrap().slots.is_empty());
        writer.upsert(&row);
        cache.invalidate(1);
        assert!(cache.snapshot(1, 42).is_none());
        cache.reset(1);
        writer.upsert(&row); // late update from the disconnected region
        assert!(cache.snapshot(1, 42).is_none());
        cache.ready(1);
        let reconnected = cache.snapshot(1, 42).unwrap();
        assert!(reconnected.slots.is_empty());
        assert!(reconnected.presets.is_none());
    }

    #[test]
    fn presets_keep_their_active_flag_and_are_sorted_and_scoped_to_the_player() {
        let cache = PlayerEquipment::default();
        let writer = cache.reset(1);
        cache.ready(1);
        assert!(cache.snapshot(1, 42).unwrap().presets.is_none());

        let mut first = EquipmentPresetState {
            entity_id: 123,
            player_entity_id: 42,
            index: 0,
            active: false,
            equipment_slots: vec![],
        };
        let second = EquipmentPresetState {
            entity_id: 124,
            index: 1,
            active: true,
            ..first.clone()
        };
        let tied = EquipmentPresetState {
            entity_id: u64::MAX,
            ..first.clone()
        };
        first.equipment_slots = vec![
            occupied(EquipmentSlotType::None, 42, GameItemType::Item),
            occupied(EquipmentSlotType::OffHand, i32::MIN, GameItemType::Cargo),
        ];
        {
            let mut region = writer.data.write();
            region.save_preset(&second);
            region.save_preset(&tied);
            region.save_preset(&first);
            region.presets_ready = true;
        }
        let presets = cache.snapshot(1, 42).unwrap().presets.unwrap();
        assert_eq!(
            presets
                .iter()
                .map(|(id, row)| (*id, row.index, row.active))
                .collect::<Vec<_>>(),
            [(123, 0, false), (u64::MAX, 0, false), (124, 1, true)]
        );
        assert_eq!(
            &*presets[0].1.slots,
            &[CachedSlot::Equipped {
                primary: EquipmentSlotType::OffHand,
                item_id: i32::MIN,
                item_type: GameItemType::Cargo,
            }]
        );
        assert!(cache.snapshot(1, 43).unwrap().presets.unwrap().is_empty());

        first.active = true;
        first.equipment_slots.clear();
        {
            let mut region = writer.data.write();
            region.save_preset(&first);
            region.remove_preset(&second);
            region.remove_preset(&tied);
        }
        let presets = cache.snapshot(1, 42).unwrap().presets.unwrap();
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].0, 123);
        assert!(presets[0].1.active);
        assert!(presets[0].1.slots.is_empty());
    }

    #[test]
    fn stats_publish_complete_generations_and_keep_older_responses_valid() {
        let cache = PlayerEquipment::default();
        let stats = |value| {
            Some(vec![CsvStatEntry {
                id: CharacterStatType::GatheringSpeed,
                value,
                is_pct: true,
            }])
        };
        cache.global_item_stats(1, stats(0.1));
        let before = cache.stats_snapshot();
        cache.begin_global_metadata();
        cache.global_item_stats(2, stats(0.2));
        cache.global_item_stats(3, stats(f32::NAN));
        assert!(Arc::ptr_eq(&before, &cache.stats_snapshot()));
        cache.finish_global_metadata();
        let loaded = cache.stats_snapshot();
        assert_eq!(loaded.len(), 2);
        assert!(loaded[&3].is_empty());
        assert_eq!(before[&1][0].value, 0.1);
        cache.global_item_stats(2, stats(0.3));
        cache.global_item_stats(3, None);
        let edited = cache.stats_snapshot();
        assert_eq!(edited.len(), 1);
        assert_eq!(edited[&2][0].value, 0.3);
        assert_eq!(loaded[&2][0].value, 0.2);
        cache.begin_global_metadata();
        cache.global_item_stats(4, stats(0.4));
        // A retry replaces an incomplete load without clearing published stats.
        cache.begin_global_metadata();
        assert!(Arc::ptr_eq(&edited, &cache.stats_snapshot()));
        cache.finish_global_metadata();
        assert!(cache.stats_snapshot().is_empty());
    }

    #[test]
    fn keeps_empty_slots_and_equipped_ids_without_descriptions() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(Default::default(), tx, Default::default());
        let cache = &state.player_equipment;
        let writer = cache.reset(1);
        writer.upsert(&EquipmentState {
            entity_id: 42,
            equipment_slots: vec![
                EquipmentSlot {
                    primary: EquipmentSlotType::MainHand,
                    item: None,
                },
                EquipmentSlot {
                    primary: EquipmentSlotType::None,
                    item: None,
                },
                occupied(EquipmentSlotType::ForestryCharm, 123, GameItemType::Item),
                occupied(EquipmentSlotType::OffHand, 123, GameItemType::Cargo),
            ],
        });
        cache.ready(1);
        let snapshot = cache.snapshot(1, 42).unwrap();
        cache.global_item_stats(
            123,
            Some(vec![CsvStatEntry {
                id: CharacterStatType::GatheringSpeed,
                value: 0.05,
                is_pct: true,
            }]),
        );
        let descriptions = state.catalog.snapshot();
        let item_stats = cache.stats_snapshot();
        let slots = resolve_slots(&item_stats, &descriptions, &snapshot.slots);
        assert_eq!(slots.len(), 3);
        assert_eq!(slots[0].slot_type, "MainHand");
        assert!(slots[0].item.is_none());
        assert_eq!(slots[1].slot_type, "ForestryCharm");
        let item = slots[1].item.as_ref().unwrap();
        assert_eq!(item.item_id, 123);
        assert_eq!(item.item_type, ItemType::Item);
        assert!(item.name.is_none());
        let stats = item.stats.as_deref().unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].stat, "GatheringSpeed");
        assert_eq!(stats[0].value, 0.05);
        assert!(stats[0].is_pct);
        assert_eq!(slots[2].slot_type, "OffHand");
        let cargo = slots[2].item.as_ref().unwrap();
        assert_eq!(cargo.item_id, 123);
        assert_eq!(cargo.item_type, ItemType::Cargo);
        assert!(cargo.stats.is_none());

        cache.begin_global_metadata();
        cache.finish_global_metadata();
        let refreshed = resolve_slots(&cache.stats_snapshot(), &descriptions, &snapshot.slots);
        assert!(refreshed[1].item.as_ref().unwrap().stats.is_none());
    }
}

#[cfg(test)]
#[path = "../../benches/equipment/replay.rs"]
mod replay;
