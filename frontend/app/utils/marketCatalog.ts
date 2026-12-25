import type { ItemOption } from "../types/ItemOption";
import type { MarketOrderStats } from "../types/MarketOrderStats";
import { raritySort } from "./index";

export type MarketFamily = {
  key: string;
  tag: string;
  variants: ItemOption[];
};

export function marketGroups(itemsGrouped: Record<string, ItemOption[]>) {
  const options = new Map<string, ItemOption>();
  const groups = [];
  for (const [tag, items] of Object.entries(itemsGrouped)) {
    const sorted = [...items].sort(
      (a, b) => a.tier - b.tier || raritySort(a.rarity, b.rarity) || a.label.localeCompare(b.label),
    );
    for (const item of sorted) options.set(item.key, item);
    groups.push({ tag: tag || "Other", items: sorted });
  }
  groups.sort((a, b) => a.tag.localeCompare(b.tag));
  return { groups, options };
}

export function marketCatalog(itemsGrouped: Record<string, ItemOption[]>) {
  const { groups: byTag, options } = marketGroups(itemsGrouped);
  const familyByKey = new Map<string, MarketFamily>();
  const groups = [];
  for (const { tag, items } of byTag) {
    const families = new Map<string, MarketFamily>();
    for (const item of items) {
      // Icons can change with rarity. Keep the lowest rarity's key stable across filters.
      const id = `${item.item_type}:${item.tier}:${item.name}`;
      let family = families.get(id);
      if (!family) {
        family = { key: item.key, tag, variants: [] };
        families.set(id, family);
      }
      family.variants.push(item);
      familyByKey.set(item.key, family);
    }
    groups.push({ tag, families: [...families.values()] });
  }
  return { groups, options, familyByKey };
}

type Counts = Record<string, Pick<MarketOrderStats, "buy" | "sell" | "total">>;

export function marketMatch(
  family: MarketFamily,
  term: string,
  buy: boolean,
  sell: boolean,
  counts: Counts | undefined,
  starred: Set<string>,
) {
  let option: ItemOption | undefined;
  let total = 0;
  let rarityCount = 0;
  let bestCount = -1;
  for (const variant of family.variants) {
    if (term && !variant.label.toLowerCase().includes(term)) continue;
    const stats = counts?.[variant.key];
    if ((buy || sell) && !(buy && Number(stats?.buy) > 0) && !(sell && Number(stats?.sell) > 0)) {
      continue;
    }

    const count = Number(stats?.total ?? 0);
    total += count;
    rarityCount++;
    // Prefer a saved rarity, otherwise open the busiest matching order book.
    if (!option || (!starred.has(option.key) && (starred.has(variant.key) || count > bestCount))) {
      option = variant;
      bestCount = count;
    }
  }
  return option && { option, total, rarityCount };
}
