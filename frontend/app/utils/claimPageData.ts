import type { ClaimDescriptionStateWithInventoryAndPlayTime } from "../types/ClaimDescriptionStateWithInventoryAndPlayTime";
import type { ClaimDescriptionStateMember } from "../types/ClaimDescriptionStateMember";
import type { InventoryItemLocation } from "../types/InventoryItemLocation";

// All tabs share one response. Keep the data used on later tabs, but don't
// serialize entire buildings, duplicate item descriptions or member inventories.
function locationsBySection(sections: Record<string, InventoryItemLocation[]>) {
  return Object.fromEntries(
    Object.entries(sections).map(([section, entries]) => [
      section,
      entries.map(({ item_id, item_type, locations }) => ({ item_id, item_type, locations })),
    ]),
  );
}

export function claimPageData(response: ClaimDescriptionStateWithInventoryAndPlayTime) {
  const { building_states, traveler_player_tasks: _playerTasks, members, inventory_locations, tool_inventory_locations, ...claim } = response;
  return {
    ...claim,
    buildingCount: building_states.length,
    inventory_locations: locationsBySection(inventory_locations),
    tool_inventory_locations: locationsBySection(tool_inventory_locations),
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
export type ClaimPageMember = ClaimPageData["members"][string];
export type ClaimPageTool = NonNullable<NonNullable<ClaimPageMember["tools"]>[number]>;