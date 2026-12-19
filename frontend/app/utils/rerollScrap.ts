import type { RecipeMetadata } from "./craftingPlan";
import { itemKey, type CraftingGraph, type CraftingIngredient } from "./craftingPlan";
import { resolveDropOutcomes } from "./dropEstimates";
import { buildMaterialPlanner, type RecipePreferences } from "./materialRequirements";
import {
  estimateRerollLine,
  FROM_MATERIALS,
  rarityRank,
  rerollPolicy,
  totalRerollBasket,
  type RerollCatalog,
} from "./rerollPlanner";

type ScrapSource = {
  gearId: number;
  yieldPerPiece: number;
  materialsPerScrap: number;
  craftsPerPiece: number;
  tiers: string[];
  materials: CraftingIngredient[];
  variants: { id: number; probability: number; yield: number }[];
};

// Price a fresh piece all the way from its first tier. Scrap whatever rarity
// the tier-up crafts actually give, rather than manufacturing a specific rarity.
export function buildScrapSources(
  graph: CraftingGraph,
  data: RecipeMetadata,
  catalog: RerollCatalog,
  preferences: { recipes?: RecipePreferences; scrap?: RecipePreferences } = {},
) {
  const scrapKeys = new Set(
    Object.values(data.item_desc)
      .filter((i) => i.tag === "Scrap")
      .map((i) => itemKey("Item", i.id)),
  );
  const yields = new Map<number, Map<string, number>>();
  for (const recipe of graph.recipes.values()) {
    if (recipe.kind !== "scrap") continue;
    const base = recipe.ingredients[0];
    const { outcomes } = resolveDropOutcomes(recipe.outputs, data);
    for (const d of outcomes) scrapKeys.add(itemKey(d.type, d.id));
    // Only use single-piece salvage without additional inputs. Credit one
    // requested scrap output, never speculative co-product sales.
    if (base?.item_type !== "Item" || base.quantity !== 1 || recipe.ingredients.length !== 1)
      continue;
    const byOutput = yields.get(base.item_id) ?? new Map<string, number>();
    for (const d of outcomes) {
      if (!d.probability || !(d.expectedQuantity > 0)) continue;
      const key = itemKey(d.type, d.id);
      byOutput.set(key, Math.max(byOutput.get(key) ?? 0, d.expectedQuantity));
    }
    yields.set(base.item_id, byOutput);
  }

  const sourceOptions = new Map<string, ScrapSource[]>();
  // Use the lowest rarity as the family target so every normal craft drop counts.
  const families = new Map<string, number>();
  for (const item of catalog.gear.values()) {
    const key = JSON.stringify([item.tier, item.tag, item.name]);
    const previous = families.get(key);
    if (
      previous === undefined ||
      rarityRank(item.rarity) < rarityRank(catalog.gear.get(previous)!.rarity)
    )
      families.set(key, item.id);
  }
  const materialPlanner = buildMaterialPlanner(graph, scrapKeys, preferences.recipes);
  for (const gearId of families.values()) {
    const outputs = yields.get(gearId);
    if (!outputs?.size) continue;
    const policy = rerollPolicy(catalog, gearId, {
      craftOnly: true,
      unitCost: materialPlanner.unitCost,
    });
    const steps = estimateRerollLine(policy, FROM_MATERIALS, 1);
    if (!steps?.length) continue;
    const terminal = new Map<number, number>();
    for (const { move, runs } of steps) {
      for (const d of move.drops) {
        if (!policy.get(d.id)?.move) terminal.set(d.id, (terminal.get(d.id) ?? 0) + runs * d.p);
      }
    }
    const { materials, crafts } = totalRerollBasket([steps]);
    const tiers = [
      ...new Set(steps.flatMap(({ move }) => move.drops.map((d) => catalog.gear.get(d.id)!.name))),
    ];
    const units = materials.reduce((n, i) => n + i.quantity * materialPlanner.unitCost(i), 0);
    for (const key of outputs.keys()) {
      const variants = [...terminal].map(([id, probability]) => ({
        id,
        probability,
        yield: yields.get(id)?.get(key) ?? 0,
      }));
      const yieldPerPiece = variants.reduce((n, v) => n + v.probability * v.yield, 0);
      if (!(yieldPerPiece > 0)) continue;
      const materialsPerScrap = units / yieldPerPiece;
      const options = sourceOptions.get(key) ?? [];
      options.push({
        gearId,
        materialsPerScrap,
        yieldPerPiece,
        craftsPerPiece: crafts,
        materials,
        tiers,
        variants,
      });
      sourceOptions.set(key, options);
    }
  }
  const sources = new Map<string, ScrapSource>();
  for (const [key, options] of sourceOptions) {
    options.sort((a, b) =>
      Math.abs(a.materialsPerScrap - b.materialsPerScrap) <= 1e-9
        ? a.gearId - b.gearId
        : a.materialsPerScrap - b.materialsPerScrap,
    );
    sources.set(key, options.find((s) => s.gearId === preferences.scrap?.[key]) ?? options[0]!);
  }
  return {
    sources,
    sourceOptions,
    materialPlanner,
    unitCost: (i: CraftingIngredient) =>
      sources.get(itemKey(i.item_type, i.item_id))?.materialsPerScrap ??
      materialPlanner.unitCost(i),
  };
}

export function supplyBasketScrap(
  total: ReturnType<typeof totalRerollBasket>,
  supply: ReturnType<typeof buildScrapSources>,
) {
  const materials = new Map<string, CraftingIngredient>();
  const batches: { scrap: CraftingIngredient; source: ScrapSource; pieces: number }[] = [];
  let crafts = total.crafts;
  function add(input: CraftingIngredient, count: number) {
    const key = itemKey(input.item_type, input.item_id);
    materials.set(key, {
      ...input,
      quantity: (materials.get(key)?.quantity ?? 0) + input.quantity * count,
    });
  }
  for (const input of total.materials) {
    const source = supply.sources.get(itemKey(input.item_type, input.item_id));
    if (!source) {
      add(input, 1);
      continue;
    }
    // Pool the whole basket before budgeting complete sacrificial pieces.
    const ratio = input.quantity / source.yieldPerPiece;
    const pieces = Math.max(1, Math.ceil(ratio - 8 * Number.EPSILON * Math.max(1, ratio)));
    batches.push({ scrap: input, source, pieces });
    crafts += pieces * source.craftsPerPiece;
    for (const material of source.materials) add(material, pieces);
  }
  const { steps, raw } = supply.materialPlanner.expand([...materials.values()]);
  return { ...total, crafts, materials: raw, processing: steps, batches };
}
