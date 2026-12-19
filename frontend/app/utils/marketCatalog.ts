import type { ItemOption } from "../types/ItemOption";
import type { MarketOrderStats } from "../types/MarketOrderStats";
import { raritySort } from "./index";

export type MarketFamily = {
  key: string;
  tag: string;
  variants: ItemOption[];
};

export function marketCatalog(itemsGrouped: Record<string, ItemOption[]>) {
  const options = new Map<string, ItemOption>();
  const familyByKey = new Map<string, MarketFamily>();
  const groups = [];

  for (const [tag, items] of Object.entries(itemsGrouped)) {
    const families = new Map<string, MarketFamily>();
    const sorted = [...items].sort(
      (a, b) => a.tier - b.tier || raritySort(a.rarity, b.rarity) || a.label.localeCompare(b.label),
    );
    for (const item of sorted) {
      // Icons can change with rarity. Keep the lowest rarity's key stable across filters.
      const id = `${item.item_type}:${item.tier}:${item.name}`;
      let family = families.get(id);
      if (!family) {
        family = { key: item.key, tag: tag || "Other", variants: [] };
        families.set(id, family);
      }
      family.variants.push(item);
      familyByKey.set(item.key, family);
      options.set(item.key, item);
    }
    groups.push({ tag: tag || "Other", families: [...families.values()] });
  }
  groups.sort((a, b) => a.tag.localeCompare(b.tag));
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
