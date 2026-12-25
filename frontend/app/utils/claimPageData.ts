import type { ClaimDescriptionStateWithInventoryAndPlayTime } from "../types/ClaimDescriptionStateWithInventoryAndPlayTime";
import type { ClaimDescriptionStateMember } from "../types/ClaimDescriptionStateMember";
import type { ExpendedRefrence } from "../types/ExpendedRefrence";
import type { InventoryItemLocation } from "../types/InventoryItemLocation";
import type { InventoryLocationEntry } from "../types/InventoryLocationEntry";

// A large claim has thousands of slots. Keep their values in the Nuxt payload
// without repeating the field names, and expand only the item being inspected.
function packLocation(entry: InventoryLocationEntry) {
  return [
    entry.owner_type,
    entry.owner_entity_id,
    entry.owner_name,
    entry.building_name,
    entry.player_owner_entity_id,
    entry.inventory_index,
    entry.cargo_index,
    entry.quantity,
  ] as const;
}

export function unpackLocation([
  owner_type, owner_entity_id, owner_name, building_name, player_owner_entity_id,
  inventory_index, cargo_index, quantity,
]: ReturnType<typeof packLocation>) {
  return {
    owner_type, owner_entity_id, owner_name, building_name, player_owner_entity_id,
    inventory_index, cargo_index, quantity,
  };
}

function inventoryBySection(
  sections: Record<string, ExpendedRefrence[]>,
  locations: Record<string, InventoryItemLocation[]>,
) {
  return Object.fromEntries(
    Object.entries(sections).map(([section, entries]) => {
      const slots = new Map<string, InventoryLocationEntry[]>();
      for (const entry of locations[section] ?? []) {
        slots.set(`${entry.item_type}:${entry.item_id}`, entry.locations);
      }
      const items = entries.map(({ item_id, item_type, quantity, item }) => ({
        item_id,
        item_type,
        quantity,
        item: {
          name: item.name,
          tier: item.tier,
          rarity: item.rarity,
          icon_asset_name: item.icon_asset_name,
        },
        locations: slots.get(`${item_type}:${item_id}`)?.map(packLocation) ?? [],
      }));
      return [section, items] as const;
    }),
  );
}

export function claimPageData(response: ClaimDescriptionStateWithInventoryAndPlayTime) {
  const {
    building_states, traveler_player_tasks: _playerTasks, traveler_tasks, members,
    inventorys, inventory_locations, tool_inventorys, tool_inventory_locations, ...claim
  } = response;
  return {
    ...claim,
    buildingCount: building_states.length,
    inventorys: inventoryBySection(inventorys, inventory_locations),
    tool_inventorys: inventoryBySection(tool_inventorys, tool_inventory_locations),
    traveler_tasks: { players: traveler_tasks.players },
    members: Object.fromEntries(
      Object.entries(members as Record<string, ClaimDescriptionStateMember>).map(([id, { inventory, ...member }]) => [
        id,
        {
          ...member,
          tools: inventory?.pockets.map(({ contents }) =>
            contents ? { tier: contents.item.tier, rarity: contents.item.rarity } : null,
          ) ?? null,
        },
      ]),
    ),
  };
}

export type ClaimPageData = ReturnType<typeof claimPageData>;
export type ClaimInventoryItem = ClaimPageData["inventorys"][string][number];
export type ClaimLocation = ReturnType<typeof unpackLocation>;
export type ClaimPageMember = ClaimPageData["members"][string];
export type ClaimPageTool = NonNullable<NonNullable<ClaimPageMember["tools"]>[number]>;
