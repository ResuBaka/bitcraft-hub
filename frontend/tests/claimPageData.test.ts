import { expect, test } from "bun:test";
import type { ClaimDescriptionStateWithInventoryAndPlayTime } from "../app/types/ClaimDescriptionStateWithInventoryAndPlayTime";
import type { InventoryLocationEntry } from "../app/types/InventoryLocationEntry";
import { claimPageData, unpackLocation } from "../app/utils/claimPageData";

const item = {
  item_id: 7,
  item_type: "Item",
  quantity: 3,
  item: { name: "Hammer", tier: 3, rarity: "Rare", icon_asset_name: "hammer", description: "Unused" },
};
const cargo = { ...item, item_type: "Cargo", item: { ...item.item, name: "Crate" } };
const slot: InventoryLocationEntry = {
  inventory_entity_id: 9007199254740999n,
  owner_entity_id: 9007199254740993n,
  player_owner_entity_id: 9007199254740995n,
  owner_type: "Building",
  owner_name: null,
  building_name: "Bank",
  building_description_id: 42,
  inventory_index: 2,
  cargo_index: 0,
  quantity: 1,
};

function snapshot() {
  const player = { ...slot, owner_type: "Player", owner_name: "Alice", building_name: null };
  return claimPageData({
    members: {},
    building_states: [],
    traveler_tasks: { players: {} },
    inventorys: { buildings: [item, cargo], players: [item], players_offline: [item] },
    inventory_locations: {
      buildings: [
        { ...cargo, locations: [{ ...slot, building_name: "Warehouse", quantity: 3 }] },
        { ...item, locations: [slot, { ...slot, cargo_index: 1, quantity: 2 }] },
      ],
      players: [{ ...item, locations: [{ ...player, quantity: 3 }] }],
    },
    tool_inventorys: { players: [item], players_offline: [item] },
    tool_inventory_locations: {
      players: [{ ...item, locations: [{ ...player, owner_name: "Bob", quantity: 3 }] }],
      players_offline: [{ ...item, locations: [] }],
    },
  } as unknown as ClaimDescriptionStateWithInventoryAndPlayTime);
}

test("claim locations preserve bank ownership, slot order and quantities for overlapping IDs", () => {
  const data = snapshot();
  const [hammer, crate] = data.inventorys.buildings!;
  expect(hammer!.item).toEqual({ name: "Hammer", tier: 3, rarity: "Rare", icon_asset_name: "hammer" });
  expect(hammer!.quantity).toBe(3);
  const locations = hammer!.locations.map(unpackLocation);
  expect(locations[0]).toEqual({
    owner_entity_id: 9007199254740993n,
    player_owner_entity_id: 9007199254740995n,
    owner_type: "Building",
    owner_name: null,
    building_name: "Bank",
    inventory_index: 2,
    cargo_index: 0,
    quantity: 1,
  });
  expect(locations[1]).toEqual({ ...locations[0], cargo_index: 1, quantity: 2 });
  expect(crate!.locations.map(unpackLocation)[0]?.building_name).toBe("Warehouse");
  expect(data).not.toHaveProperty("inventory_locations");
  expect(data).not.toHaveProperty("tool_inventory_locations");
});

test("player, tool and offline inventory sections have independent locations", () => {
  const { inventorys, tool_inventorys } = snapshot();
  expect(inventorys.players![0]!.locations.map(unpackLocation)[0]?.owner_name).toBe("Alice");
  expect(tool_inventorys.players![0]!.locations.map(unpackLocation)[0]?.owner_name).toBe("Bob");
  expect(inventorys.players_offline![0]!.locations).toEqual([]);
  expect(tool_inventorys.players_offline![0]!.locations).toEqual([]);
});
