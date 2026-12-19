import {
  estimateCraftingAttempts,
  itemKey,
  type CraftingGraph,
  type CraftingIngredient,
  type GraphRecipe,
  type GraphItem,
  type RecipeOutput,
} from "./craftingPlan";

const keyOf = (s: CraftingIngredient) => itemKey(s.item_type, s.item_id);
const wholeUnits = (n: number) => Math.max(1, Math.ceil(n - 8 * Number.EPSILON * Math.max(1, n)));
export type RecipePreferences = Readonly<Record<string, number>>;
type Route = { recipe: GraphRecipe; output: RecipeOutput };

// Use the crafting graph's productive ranks to keep processing routes acyclic.
// Price one unit at average yield for comparisons; size whole batches only once
// the combined demand from all the basket's consumers is known.
export function buildMaterialPlanner(
  graph: CraftingGraph,
  excluded: ReadonlySet<string>,
  preferences: RecipePreferences = {},
) {
  const costs = new Map<string, number>();
  const routes = new Map<string, Route>();
  const candidates = new Map<string, readonly RecipeOutput[]>();
  const pinned = new Map<string, number>();
  for (const [key, item] of graph.items) {
    const selected = item.craftingRecipes.find(
      (o) => o.recipeId === preferences[key] && o.expectedQuantity > 0,
    );
    if (selected) pinned.set(key, selected.recipeId);
    candidates.set(key, selected ? [selected] : item.craftingRecipes);
  }
  const sorted = [...graph.items].sort(([, a], [, b]) => a.rank - b.rank);
  // A manually chosen recipe may have a longer production chain than the
  // automatic one. Recompute productive depths under the pinned recipes so
  // its inputs are still priced first and all shared demand is pooled correctly.
  const depths = new Map<string, number>();
  if (pinned.size) {
    let changed: boolean;
    do {
      changed = false;
      for (const [key, item] of sorted) {
        if (excluded.has(key)) continue;
        let depth = !item.craftingRecipes.length || item.gatherOnly ? 0 : Infinity;
        if (depth !== 0)
          for (const output of candidates.get(key)!) {
            if (!(output.expectedQuantity > 0)) continue;
            const inputs = graph.recipes.get(output.recipeId)!.ingredients;
            depth = Math.min(
              depth,
              1 + Math.max(0, ...inputs.map((i) => depths.get(keyOf(i)) ?? Infinity)),
            );
          }
        if (depth < (depths.get(key) ?? Infinity)) {
          depths.set(key, depth);
          changed = true;
        }
      }
    } while (changed);
    sorted.sort(([a], [b]) => (depths.get(a) ?? Infinity) - (depths.get(b) ?? Infinity));
  }
  const depthOf = (key: string) =>
    pinned.size ? (depths.get(key) ?? Infinity) : (graph.items.get(key)?.rank ?? Infinity);
  const unitCost = (s: CraftingIngredient) => costs.get(keyOf(s)) ?? 1;
  for (const [key, item] of sorted) {
    let best = Infinity;
    if (!excluded.has(key)) {
      if (!item.craftingRecipes.length || item.gatherOnly) best = 1;
      else
        for (const output of candidates.get(key)!) {
          const recipe = graph.recipes.get(output.recipeId)!;
          if (
            !(output.expectedQuantity > 0) ||
            !recipe.ingredients.every((i) => depthOf(keyOf(i)) < depthOf(key))
          )
            continue;
          const cost =
            recipe.ingredients.reduce((n, i) => n + i.quantity * unitCost(i), 0) /
            output.expectedQuantity;
          if (
            Number.isFinite(cost) &&
            (cost < best || (cost === best && output.key === item.defaultRecipe))
          ) {
            best = cost;
            routes.set(key, { recipe, output });
          }
        }
    }
    costs.set(key, best);
  }

  const choicesCache = new Map<string, Route[]>();
  function choicesFor(key: string, item: GraphItem) {
    const cached = choicesCache.get(key);
    if (cached) return cached;
    // An alternative is selectable if its inputs can be produced without the
    // item being chosen. Follow other pins, but allow auto dependencies to adapt.
    const proven = new Set<string>();
    const active = new Set([key]);
    function independent(input: CraftingIngredient): boolean {
      const k = keyOf(input);
      if (active.has(k) || !Number.isFinite(unitCost(input))) return false;
      if (depthOf(k) < depthOf(key) || proven.has(k)) return true;
      active.add(k);
      const ok = (candidates.get(k) ?? []).some(
        (o) =>
          o.expectedQuantity > 0 && graph.recipes.get(o.recipeId)!.ingredients.every(independent),
      );
      active.delete(k);
      if (ok) proven.add(k);
      return ok;
    }
    const choices = item.craftingRecipes.flatMap((output) => {
      const recipe = graph.recipes.get(output.recipeId)!;
      return output.expectedQuantity > 0 && recipe.ingredients.every(independent)
        ? [{ recipe, output }]
        : [];
    });
    choicesCache.set(key, choices);
    return choices;
  }
  const ordered = [...routes].reverse();
  function expand(direct: readonly CraftingIngredient[]) {
    const demand = new Map<string, CraftingIngredient>();
    const steps: {
      output: CraftingIngredient;
      runs: number;
      inputs: CraftingIngredient[];
      recipeId: number;
      choices: Route[];
    }[] = [];
    function add(i: CraftingIngredient) {
      const key = keyOf(i);
      demand.set(key, { ...i, quantity: i.quantity + (demand.get(key)?.quantity ?? 0) });
    }
    direct.forEach(add);
    // Higher ranks consume lower ones. For example, logs for fuel and logs
    // for planks accumulate before deciding how many trunks to split.
    for (const [key, { recipe, output }] of ordered) {
      const needed = demand.get(key);
      if (!needed) continue;
      demand.delete(key);
      const runs = estimateCraftingAttempts(output, wholeUnits(needed.quantity));
      const inputs = recipe.ingredients.map((i) => ({ ...i, quantity: i.quantity * runs }));
      steps.push({
        output: needed,
        runs,
        inputs,
        recipeId: recipe.id,
        choices: choicesFor(key, graph.items.get(key)!),
      });
      inputs.forEach(add);
    }
    return {
      steps: steps.reverse(),
      raw: [...demand.values()].map((i) => ({ ...i, quantity: wholeUnits(i.quantity) })),
    };
  }
  return { unitCost, expand };
}
