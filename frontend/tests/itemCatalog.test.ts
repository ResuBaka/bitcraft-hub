import { expect, test } from "bun:test";
import type { ItemsAndCargollResponse } from "../app/types/ItemsAndCargollResponse";
import { inventoryLabels, itemNames } from "../app/utils/itemCatalog";

test("traveler names and inventory rarity initials retain separate item and cargo keys", () => {
  const source = {
    item_desc: { 17: { name: "Bow", rarity: "Rare" } },
    cargo_desc: { 17: { name: "Trunk", rarity: "Common" } },
  } as ItemsAndCargollResponse;
  expect(itemNames(source)).toEqual({ Item: { 17: "Bow" }, Cargo: { 17: "Trunk" } });
  expect(inventoryLabels(source)).toEqual({ Item: { 17: "Bow R" }, Cargo: { 17: "Trunk C" } });
});
