import { expect, test } from "bun:test";
import type { RecipesAllResponse } from "../app/types/RecipesAllResponse";
import { buildCraftingGraph } from "../app/utils/craftingPlan";
import {
  buildRerollCatalog,
  estimateRerollLine,
  FROM_MATERIALS,
  rerollPolicy,
  totalRerollBasket,
} from "../app/utils/rerollPlanner";
import { buildScrapSources, supplyBasketScrap } from "../app/utils/rerollScrap";
import { buildMaterialPlanner } from "../app/utils/materialRequirements";

const stack = (id: number, quantity = 1) => ({ item_id: id, item_type: "Item", quantity });
function fixture(upgradeChance = 0.5) {
  const item = (id: number, tier: number, rarity = "Common", item_list_id = 0) => ({
    id,
    tier,
    rarity,
    item_list_id,
    name: `T${tier} Axe`,
    tag: "Axe",
  });
  const roll = (id: number, low: number, high: number, p: number) => ({
    id,
    possibilities: [
      { probability: 1 - p, items: [stack(low)] },
      { probability: p, items: [stack(high)] },
    ],
  });
  const recipe = (
    id: number,
    inputs: ReturnType<typeof stack>[],
    output: number,
    reroll = false,
  ) => ({
    id,
    name: reroll ? "Recraft {1}" : "Craft {0}",
    actions_required: 10,
    consumed_item_stacks: inputs,
    crafted_item_stacks: [stack(output)],
  });
  return {
    item_desc: {
      1: item(1, 1),
      2: item(2, 1, "Uncommon"),
      3: item(3, 2),
      4: item(4, 2, "Uncommon"),
      10: item(10, 1, "Common", 10),
      11: item(11, 2, "Common", 11),
      12: item(12, 2, "Common", 12),
    },
    item_list_desc: {
      10: roll(10, 1, 2, 0.25),
      11: roll(11, 3, 4, upgradeChance),
      12: roll(12, 3, 4, 0.25),
    },
    cargo_desc: {},
    recipes: {
      1: recipe(1, [stack(90)], 1),
      2: recipe(2, [stack(1), stack(91)], 10, true),
      3: recipe(3, [stack(1), stack(92)], 11),
      4: recipe(4, [stack(2), stack(92)], 4),
      5: recipe(5, [stack(3), stack(93, 3)], 12, true),
    },
  } as unknown as RecipesAllResponse;
}

function policy(data: RecipesAllResponse, target: number) {
  return rerollPolicy(buildRerollCatalog(buildCraftingGraph(data), data), target);
}

test("take the tier-up drop first; reroll only the copies that miss", () => {
  const choices = policy(fixture(), 4);
  const steps = estimateRerollLine(choices, FROM_MATERIALS, 2)!;
  const owned = estimateRerollLine(choices, 3, 1)!;
  expect(steps.map((s) => [s.move.recipe.id, s.runs])).toEqual([
    [1, 2],
    [3, 2],
    [5, 4],
  ]);
  const total = totalRerollBasket([steps, owned]);
  expect(total.crafts).toBe(4);
  expect(total.rerolls).toBe(8);
  expect(total.materials.map((i) => [i.item_id, i.quantity])).toEqual([
    [90, 2],
    [92, 2],
    [93, 24],
  ]);
});

test("reroll early when it saves attempts, then use the upgraded piece in the next craft", () => {
  const data = fixture(0.05);
  data.item_list_desc[12]!.possibilities[0]!.probability = 0.99;
  data.item_list_desc[12]!.possibilities[1]!.probability = 0.01;
  const steps = estimateRerollLine(policy(data, 4), 1, 1)!;
  expect(steps.map((s) => [s.move.recipe.id, s.runs])).toEqual([
    [2, 4],
    [4, 1],
  ]);
});

test("higher rarity already meets a minimum; unrelated starts and invalid counts have no estimate", () => {
  const choices = policy(fixture(), 3);
  expect(estimateRerollLine(choices, 4, 2)).toEqual([]);
  expect(estimateRerollLine(choices, 90, 1)).toBeUndefined();
  expect(estimateRerollLine(choices, 1, 1.5)).toBeUndefined();
});

test("a missing drop is not treated as a returned piece", () => {
  const data = fixture();
  data.item_list_desc[12]!.possibilities[0]!.probability = 0.5;
  expect(estimateRerollLine(policy(data, 4), 3, 1)).toBeUndefined();
});

function salvageFixture() {
  const data = fixture();
  // T2 axes: 50% common => 1 scrap, 50% uncommon => 5 scrap.
  for (const [id, gear, quantity] of [
    [6, 3, 1],
    [7, 4, 5],
  ] as const) {
    data.recipes[id] = {
      ...data.recipes[1]!,
      id,
      name: "Scrap {1}",
      consumed_item_stacks: [{ ...data.recipes[1]!.consumed_item_stacks[0]!, item_id: gear }],
      crafted_item_stacks: [{ ...data.recipes[1]!.crafted_item_stacks[0]!, item_id: 93, quantity }],
    };
  }
  return data;
}

test("budget whole spare tools once per basket, including their first tier and random rarity yields", () => {
  const data = salvageFixture();
  data.recipes[5]!.consumed_item_stacks[1]!.quantity = 1;
  const graph = buildCraftingGraph(data);
  const catalog = buildRerollCatalog(graph, data);
  const supply = buildScrapSources(graph, data, catalog);
  const source = supply.sources.get("Item:93")!;
  expect(source.yieldPerPiece).toBe(3);
  expect(source.craftsPerPiece).toBe(2);
  expect(source.materialsPerScrap).toBeCloseTo(2 / 3);

  // Two owned T2 axes: 4 rerolls each, costing a pooled 8 scrap (round
  // 8/3 up to 3 pieces once, not 4 pieces by rounding each line).
  const plan = estimateRerollLine(rerollPolicy(catalog, 4, { unitCost: supply.unitCost }), 3, 1)!;
  const total = supplyBasketScrap(totalRerollBasket([plan, plan]), supply);
  expect(total.batches.map((b) => [b.scrap.quantity, b.pieces])).toEqual([[8, 3]]);
  expect(total.rerolls).toBe(8);
  expect(total.crafts).toBe(6);
  expect(total.materials.map((i) => [i.item_id, i.quantity])).toEqual([
    [90, 3],
    [92, 3],
  ]);
});

test("expensive scrap production can favor rerolling before the tier-up", () => {
  const data = salvageFixture();
  data.recipes[1]!.consumed_item_stacks[0]!.quantity = 100;
  const graph = buildCraftingGraph(data);
  const catalog = buildRerollCatalog(graph, data);
  const supply = buildScrapSources(graph, data, catalog);
  const steps = (priority: "materials" | "rerolls") =>
    estimateRerollLine(
      rerollPolicy(catalog, 4, { priority, unitCost: supply.unitCost }),
      1,
      1,
    )!.map((s) => s.move.recipe.id);
  expect(steps("materials")).toEqual([2, 4]);
  expect(steps("rerolls")).toEqual([3, 5]);
});

test("a spare that needs its own scrap to craft cannot bootstrap a scrap supply", () => {
  const data = salvageFixture();
  data.recipes[1]!.consumed_item_stacks[0]!.item_id = 93;
  const graph = buildCraftingGraph(data);
  const catalog = buildRerollCatalog(graph, data);
  const supply = buildScrapSources(graph, data, catalog);
  expect(supply.sources.has("Item:93")).toBe(false);
  expect(
    estimateRerollLine(rerollPolicy(catalog, 4, { unitCost: supply.unitCost }), 3, 1),
  ).toBeUndefined();
});

test("expand ingots and planks through concentrate, ore chunks and shared smelting wood for the whole basket", () => {
  const data = salvageFixture();
  // Existing fixture uses items 90 and 92 when crafting both keepers and spares.
  // 90 = ingot, 92 = plank; IDs 100 and 101 are cargo (ore chunk, trunk).
  const input = (id: number, quantity = 1, type: "Item" | "Cargo" = "Item") => ({
    ...data.recipes[1]!.consumed_item_stacks[0]!,
    item_id: id,
    item_type: type,
    quantity,
  });
  function normal(id: number, inputs: ReturnType<typeof input>[], output: number, qty = 1) {
    data.recipes[id] = {
      ...data.recipes[1]!,
      id,
      consumed_item_stacks: inputs,
      crafted_item_stacks: [
        { ...data.recipes[1]!.crafted_item_stacks[0]!, item_id: output, quantity: qty },
      ],
    };
  }
  normal(20, [input(94)], 90); // Forge molten ore to ingot.
  normal(21, [input(95), input(96)], 94); // Smelt concentrate with one log.
  normal(22, [input(97, 2)], 95); // Two ore pieces per concentrate.
  normal(23, [input(100, 1, "Cargo")], 97, 4);
  normal(24, [input(101, 1, "Cargo")], 96, 6);
  normal(25, [input(96, 7)], 92, 6); // Seven logs for a batch of six planks.
  const graph = buildCraftingGraph(data);
  const catalog = buildRerollCatalog(graph, data);
  const supply = buildScrapSources(graph, data, catalog);
  // Craft and keep one T2 axe; separately reroll one owned T2 axe from
  // common to uncommon: 12 scrap needs 4 fresh axes. Five axes in all.
  const keep = estimateRerollLine(rerollPolicy(catalog, 3), FROM_MATERIALS, 1)!;
  const reroll = estimateRerollLine(rerollPolicy(catalog, 4), 3, 1)!;
  const total = supplyBasketScrap(totalRerollBasket([keep, reroll]), supply);
  expect(total.batches[0]?.pieces).toBe(4);
  // 5 ingots = 10 ore pieces (3 chunks) + 5 logs. 5 planks require one
  // batch consuming 7 logs. Pool all 12 logs: 2 trunks, not 1 + 2.
  expect(total.materials.map((i) => [i.item_type, i.item_id, i.quantity]).sort()).toEqual([
    ["Cargo", 100, 3],
    ["Cargo", 101, 2],
  ]);
  expect(
    total.processing
      .find((s) => s.output.item_id === 94)
      ?.inputs.map((i) => [i.item_id, i.quantity]),
  ).toEqual([
    [95, 5],
    [96, 5],
  ]);
  expect(supply.sources.get("Item:93")!.materialsPerScrap).toBeCloseTo((0.5 + 1 / 6 + 7 / 36) / 3);
});

test("use expected drop yield when a processing recipe does not always return its output", () => {
  const data = fixture();
  delete data.recipes[4]; // No guaranteed alternative using an existing uncommon axe.
  const graph = buildCraftingGraph(data);
  const planner = buildMaterialPlanner(graph, new Set());
  // An ordinary T2 tier-up rolls item 4 half the time and needs a T1 axe
  // and a unit of material 92 per attempt; raw materials include both.
  const raw = planner.expand([{ item_id: 4, item_type: "Item", quantity: 2 }]).raw;
  expect(raw.map((i) => [i.item_id, i.quantity]).sort()).toEqual([
    [90, 4],
    [92, 4],
  ]);
});

test("a material recipe override can take a deeper route and reprices the gear made for scrap", () => {
  const data = salvageFixture();
  function craft(id: number, out: number, from: number, quantity = 1) {
    data.recipes[id] = {
      ...data.recipes[1]!,
      id,
      consumed_item_stacks: [
        { ...data.recipes[1]!.consumed_item_stacks[0]!, item_id: from, quantity },
      ],
      crafted_item_stacks: [{ ...data.recipes[1]!.crafted_item_stacks[0]!, item_id: out }],
    };
  }
  craft(20, 92, 200);
  craft(21, 92, 201);
  craft(22, 201, 202, 3);
  craft(23, 203, 92);
  craft(24, 92, 203); // Only way to get 203 is to already have 92.
  const graph = buildCraftingGraph(data);
  const catalog = buildRerollCatalog(graph, data);
  const basket = totalRerollBasket([estimateRerollLine(rerollPolicy(catalog, 4), 3, 1)!]);
  function plan(recipes: Record<string, number>) {
    const supply = buildScrapSources(graph, data, catalog, { recipes });
    return {
      total: supplyBasketScrap(basket, supply),
      price: supply.sources.get("Item:93")!.materialsPerScrap,
    };
  }
  const automatic = plan({});
  const step = automatic.total.processing.find((s) => s.output.item_id === 92)!;
  expect(step.recipeId).toBe(20);
  expect(step.choices.map((c) => c.recipe.id)).toEqual([20, 21]);
  const manual = plan({ "Item:92": 21 });
  expect(manual.total.processing.map((s) => s.recipeId)).toEqual([22, 21]);
  expect(manual.total.materials.map((i) => [i.item_id, i.quantity]).sort()).toEqual([
    [202, 12],
    [90, 4],
  ]);
  expect(manual.price).toBeCloseTo(4 / 3);
  expect(plan({ "Item:92": 99999 })).toEqual(automatic); // Stale saved ID falls back to automatic.
});

test("choosing which gear to scrap changes both its unit cost and the extra crafting shopping list", () => {
  const data = salvageFixture();
  data.item_desc[8] = { ...data.item_desc[3]!, id: 8, name: "Alternate tool" };
  data.recipes[8] = {
    ...data.recipes[1]!,
    id: 8,
    consumed_item_stacks: [
      { ...data.recipes[1]!.consumed_item_stacks[0]!, item_id: 99, quantity: 5 },
    ],
    crafted_item_stacks: [{ ...data.recipes[1]!.crafted_item_stacks[0]!, item_id: 8 }],
  };
  data.recipes[9] = {
    ...data.recipes[6]!,
    id: 9,
    consumed_item_stacks: [{ ...data.recipes[6]!.consumed_item_stacks[0]!, item_id: 8 }],
  };
  const graph = buildCraftingGraph(data);
  const catalog = buildRerollCatalog(graph, data);
  const supply = buildScrapSources(graph, data, catalog, { scrap: { "Item:93": 8 } });
  expect(supply.sourceOptions.get("Item:93")!.map((s) => s.gearId)).toEqual([3, 8]);
  expect(supply.unitCost({ item_type: "Item", item_id: 93, quantity: 1 })).toBe(5);
  const basket = totalRerollBasket([estimateRerollLine(rerollPolicy(catalog, 4), 3, 1)!]);
  const total = supplyBasketScrap(basket, supply);
  expect(total.batches[0]!.pieces).toBe(12);
  expect(total.materials.map((i) => [i.item_id, i.quantity])).toEqual([[99, 60]]);
});
