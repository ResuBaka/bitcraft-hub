import type { RecipeItem, RecipeMetadata } from "./craftingPlan";
import {
  itemKey,
  type CraftingGraph,
  type CraftingIngredient,
  type GraphRecipe,
} from "./craftingPlan";
import { resolveDropOutcomes, type DropOutcome } from "./dropEstimates";

const rarities = ["Default", "Common", "Uncommon", "Rare", "Epic", "Legendary", "Mythic"];
export const rarityRank = (rarity: RecipeItem["rarity"]) => rarities.indexOf(rarity);
const rank = (item: RecipeItem) => item.tier * rarities.length + rarityRank(item.rarity);
const familyKey = (item: RecipeItem) => JSON.stringify([item.tier, item.tag, item.name]);
// No equipment in hand yet. Game item IDs are positive.
export const FROM_MATERIALS = -1;
type Move = {
  recipe: GraphRecipe;
  from: number;
  materials: readonly CraftingIngredient[];
  drops: { id: number; p: number }[];
};
export type RerollCatalog = ReturnType<typeof buildRerollCatalog>;

export function buildRerollCatalog(graph: CraftingGraph, data: RecipeMetadata) {
  const gear = new Map<number, RecipeItem>();
  const recipes = new Map<GraphRecipe, DropOutcome[]>();
  function include(id: number) {
    const item = data.item_desc[id];
    if (item && !item.item_list_id) gear.set(id, item);
  }
  // A move must produce exactly one piece. Marginal probabilities alone cannot
  // distinguish an exclusive roll from a bundle of independently dropped items.
  function singlePiece(stacks: readonly CraftingIngredient[], path = new Set<number>()): boolean {
    const s = stacks[0];
    if (stacks.length !== 1 || !s || s.quantity !== 1 || s.item_type !== "Item") return false;
    const desc = data.item_desc[s.item_id];
    if (!desc) return false;
    if (!desc.item_list_id) return true;
    const list = data.item_list_desc[desc.item_list_id];
    if (!list || path.has(list.id)) return false;
    path.add(list.id);
    const valid = list.possibilities.every((p) => p.probability <= 0 || singlePiece(p.items, path));
    path.delete(list.id);
    return valid;
  }
  for (const recipe of graph.recipes.values()) {
    const base = recipe.ingredients[0];
    // Some pieces can be made as scrap stock even if they have no reroll.
    if (recipe.kind === "scrap" && base?.item_type === "Item") include(base.item_id);
    if (recipe.kind !== "recraft" || base?.item_type !== "Item" || !singlePiece(recipe.outputs))
      continue;
    include(base.item_id);
    const { outcomes } = resolveDropOutcomes(recipe.outputs, data);
    for (const drop of outcomes) include(drop.id);
    recipes.set(recipe, outcomes);
  }
  // Walk back to the first craftable tier, which need not itself have a reroll.
  for (const item of gear.values()) {
    for (const edge of graph.items.get(itemKey("Item", item.id))?.craftingRecipes ?? []) {
      const recipe = graph.recipes.get(edge.recipeId)!;
      if (!recipes.has(recipe) && singlePiece(recipe.outputs)) {
        recipes.set(recipe, resolveDropOutcomes(recipe.outputs, data).outcomes);
      }
      for (const input of recipe.ingredients) {
        const prev = input.item_type === "Item" ? data.item_desc[input.item_id] : undefined;
        if (prev && prev.tag === item.tag && prev.tier < item.tier) include(prev.id);
      }
    }
  }

  const incoming = new Map<number, Move[]>();
  for (const [recipe, drops] of recipes) {
    const inputs = recipe.ingredients.filter((i) => i.item_type === "Item" && gear.has(i.item_id));
    const base = inputs[0];
    if (inputs.length > 1 || (base && base.quantity !== 1)) continue;
    const from = base?.item_id ?? FROM_MATERIALS;
    if (drops.some((d) => !gear.has(d.id) || d.probability === null)) continue;
    const total = drops.reduce((n, d) => n + d.probability!, 0);
    if (Math.abs(total - 1) > 1e-6) continue;
    const progress = drops.filter((d) => d.id !== from);
    if (
      !progress.length ||
      (base && progress.some((d) => rank(gear.get(d.id)!) <= rank(gear.get(from)!)))
    )
      continue;
    const move: Move = {
      recipe,
      from,
      materials: recipe.ingredients.filter((i) => i !== base),
      drops: drops.map((d) => ({ id: d.id, p: d.probability! / total })),
    };
    for (const drop of progress) {
      const entries = incoming.get(drop.id) ?? [];
      entries.push(move);
      incoming.set(drop.id, entries);
    }
  }
  // Pricing scrap evaluates a policy per family. Index the acceptable terminal
  // rarities once so each policy only has to visit its own variants.
  const families = new Map<string, RecipeItem[]>();
  for (const item of gear.values()) {
    const key = familyKey(item);
    const family = families.get(key);
    if (family) family.push(item);
    else families.set(key, [item]);
  }
  return { gear, incoming, families };
}

type Choice = { move?: Move; rerolls: number; materials: number; progress: number };
export type PlanPriority = "materials" | "rerolls";
export function rerollPolicy(
  catalog: RerollCatalog,
  targetId: number,
  options: {
    priority?: PlanPriority;
    unitCost?: (input: CraftingIngredient) => number;
    craftOnly?: boolean;
  } = {},
) {
  const target = catalog.gear.get(targetId);
  const policy = new Map<number, Choice>();
  if (!target) return policy;
  const candidates = new Map<number, Set<Move>>();
  const pending = new Set<number>();
  for (const item of catalog.families.get(familyKey(target))!) {
    if (rank(item) >= rank(target)) {
      policy.set(item.id, { rerolls: 0, materials: 0, progress: 1 });
      pending.add(item.id);
    }
  }
  for (const id of pending) {
    for (const move of catalog.incoming.get(id) ?? []) {
      if (options.craftOnly && move.recipe.kind !== "craft") continue;
      pending.add(move.from);
      const moves = candidates.get(move.from) ?? new Set();
      moves.add(move);
      candidates.set(move.from, moves);
    }
  }
  const order = (id: number) => (id === FROM_MATERIALS ? -Infinity : rank(catalog.gear.get(id)!));
  // All non-self outcomes advance in tier/rarity. Solve backward once;
  // a self-return repeats until progress, at mean cost 1 / P(progress).
  for (const [id, moves] of [...candidates].sort(([a], [b]) => order(b) - order(a))) {
    if (policy.has(id)) continue;
    let best: Choice | undefined;
    for (const move of moves) {
      const forward = move.drops.filter((d) => d.id !== id);
      if (!forward.every((d) => policy.has(d.id))) continue;
      const progress = forward.reduce((sum, d) => sum + d.p, 0);
      let rerolls = move.recipe.kind === "recraft" ? 1 : 0;
      let materials = move.materials.reduce(
        (n, i) => n + i.quantity * (options.unitCost?.(i) ?? 1),
        0,
      );
      if (!Number.isFinite(materials)) continue;
      for (const drop of forward) {
        const next = policy.get(drop.id)!;
        rerolls += drop.p * next.rerolls;
        materials += drop.p * next.materials;
      }
      rerolls /= progress;
      materials /= progress;
      const byMaterials = options.priority === "materials";
      const primary = byMaterials ? materials : rerolls;
      const secondary = byMaterials ? rerolls : materials;
      const bestPrimary = (byMaterials ? best?.materials : best?.rerolls) ?? Infinity;
      const bestSecondary = (byMaterials ? best?.rerolls : best?.materials) ?? Infinity;
      if (
        primary < bestPrimary - 1e-9 ||
        (Math.abs(primary - bestPrimary) <= 1e-9 && secondary < bestSecondary)
      )
        best = { move, progress, rerolls, materials };
    }
    if (best) policy.set(id, best);
  }
  return policy;
}

export function estimateRerollLine(
  policy: ReturnType<typeof rerollPolicy>,
  start: number,
  quantity: number,
) {
  if (!Number.isSafeInteger(quantity) || quantity < 1 || !policy.has(start)) return;
  const visits = new Map([[start, quantity]]);
  const steps: { move: Move; runs: number }[] = [];
  // Policy insertion order is downstream-first, so all contributions to each
  // state's demand have arrived before expanding its ingredients.
  for (const [id, choice] of [...policy].reverse()) {
    const copies = visits.get(id);
    if (!copies || !choice.move) continue;
    const runs = copies / choice.progress;
    steps.push({ move: choice.move, runs });
    for (const d of choice.move.drops) {
      if (d.id !== id) visits.set(d.id, (visits.get(d.id) ?? 0) + runs * d.p);
    }
  }
  return steps;
}

export function totalRerollBasket(lines: NonNullable<ReturnType<typeof estimateRerollLine>>[]) {
  const materials = new Map<string, CraftingIngredient>();
  let crafts = 0,
    rerolls = 0;
  for (const steps of lines) {
    for (const { move, runs } of steps) {
      if (move.recipe.kind === "recraft") rerolls += runs;
      else crafts += runs;
      for (const input of move.materials) {
        const key = itemKey(input.item_type, input.item_id);
        materials.set(key, {
          ...input,
          quantity: (materials.get(key)?.quantity ?? 0) + runs * input.quantity,
        });
      }
    }
  }
  return { crafts, rerolls, materials: [...materials.values()] };
}
