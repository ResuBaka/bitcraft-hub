import type { ItemDesc } from "../types/ItemDesc";
import type { ItemsAndCargollResponse } from "../types/ItemsAndCargollResponse";

// Keep the API's numeric keys (item and cargo IDs can overlap). Most views
// only need a label or icon from the thousands of descriptions in a catalog.
export function projectDescriptions<T, U>(source: Record<number, T>, project: (row: T) => U) {
  const result: Record<number, U> = {};
  for (const id in source) result[id] = project(source[id]!);
  return result;
}

export function itemNames({ item_desc, cargo_desc }: ItemsAndCargollResponse) {
  return {
    Item: projectDescriptions(item_desc, (item) => item.name),
    Cargo: projectDescriptions(cargo_desc, (item) => item.name),
  };
}

export function inventoryLabels({ item_desc, cargo_desc }: ItemsAndCargollResponse) {
  const label = ({ name, rarity }: Pick<ItemDesc, "name" | "rarity">) => `${name} ${rarity[0]}`;
  return {
    Item: projectDescriptions(item_desc, label),
    Cargo: projectDescriptions(cargo_desc, label),
  };
}
