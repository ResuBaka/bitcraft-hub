import { expect, test } from "bun:test";
import type { ItemOption } from "../app/types/ItemOption";
import { marketCatalog, marketGroups, marketMatch } from "../app/utils/marketCatalog";

function bow(id: number, rarity: string, tier = 5): ItemOption {
  return {
    id,
    key: `0:${id}`,
    label: `Bow - ${rarity} - T${tier}`,
    name: "Bow",
    item_type: "Item",
    tag: "Tools",
    icon_asset_name: `Bow_${rarity}`,
    tier,
    rarity,
  };
}

const common = bow(1, "Common");
const epic = bow(2, "Epic");
const rare = bow(3, "Rare");

test("claim market indexes each variant once and preserves the input ordering", () => {
  const tools = [epic, common, rare];
  const { groups, options } = marketGroups({ Tools: tools, "": [bow(4, "Rare")] });
  expect(groups.map((group) => group.tag)).toEqual(["Other", "Tools"]);
  expect(groups[1]!.items).toEqual([common, rare, epic]);
  expect(groups[1]!.items[2]).toBe(options.get(epic.key)!);
  expect(options.get(epic.key)).toBe(epic);
  expect(tools[0]).toBe(epic);
});

test("market groups rarity-specific icons without merging tiers, categories, or cargo", () => {
  const { familyByKey, options } = marketCatalog({
    Tools: [epic, bow(4, "Rare", 6), { ...common, key: "1:1", item_type: "Cargo" }, common, rare],
    Other: [{ ...bow(5, "Rare"), tag: "Other" }],
  });
  expect(new Set(familyByKey.values()).size).toBe(4);
  expect(familyByKey.get(epic.key)?.variants).toEqual([common, rare, epic]);
  expect(options.get(epic.key)).toEqual(epic);
});

test("market counts and defaults use only variants matching the search and order filters", () => {
  const family = marketCatalog({ Tools: [common, epic, rare] }).familyByKey.get(common.key)!;
  const counts = {
    [epic.key]: { buy: 0n, sell: 4n, total: 4n },
    [rare.key]: { buy: 2n, sell: 0n, total: 2n },
  };
  const starred = new Set([rare.key]);
  expect(marketMatch(family, "", false, false, counts, new Set())).toEqual({
    option: epic,
    total: 6,
    rarityCount: 3,
  });
  expect(marketMatch(family, "", true, true, counts, starred)).toEqual({
    option: rare,
    total: 6,
    rarityCount: 2,
  });
  expect(marketMatch(family, "", false, true, counts, starred)).toEqual({
    option: epic,
    total: 4,
    rarityCount: 1,
  });
  expect(marketMatch(family, "rare", false, true, counts, starred)).toBeUndefined();
  expect(marketMatch(family, "epic", false, false, undefined, starred)?.option).toBe(epic);
});
