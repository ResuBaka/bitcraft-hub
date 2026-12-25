<script setup lang="ts">
import { useLocalStorage } from "@vueuse/core";
import type { RecipesAllResponse } from "~/types/RecipesAllResponse";
import {
  buildCraftingCatalog,
  type CraftingCatalog,
  itemKey,
  type CraftingIngredient,
  type GraphRecipe,
  type RecipeItem,
  type RecipeOutput,
} from "~/utils/craftingPlan";
import {
  buildRerollCatalog,
  estimateRerollLine,
  FROM_MATERIALS,
  rerollPolicy,
  totalRerollBasket,
  type PlanPriority,
} from "~/utils/rerollPlanner";
import { buildScrapSources, supplyBasketScrap } from "~/utils/rerollScrap";
import { raritySort, tierToTextClass } from "~/utils";

useSeoMeta({
  title: "Equipment reroll planner",
  description: "Plan crafts, rerolls and materials for a basket of BitCraft equipment.",
});
const { data, status, refresh } = useFetchMsPack<RecipesAllResponse, CraftingCatalog>(
  () => "/recipes/get_all",
  { key: "crafting:catalog", deep: false, transform: buildCraftingCatalog },
);
const recipePrefs = useLocalStorage<Record<string, number>>("bitcraft-hub@reroll-recipes", {});
const scrapPrefs = useLocalStorage<Record<string, number>>("bitcraft-hub@reroll-scrap-sources", {});
function setPreference(kind: "recipe" | "scrap", input: CraftingIngredient, value: number) {
  const prefs = kind === "recipe" ? recipePrefs : scrapPrefs;
  const key = itemKey(input.item_type, input.item_id);
  if (value === -1) delete prefs.value[key];
  else prefs.value[key] = value;
}
const catalog = computed(() => {
  if (!data.value) return;
  const { graph } = data.value;
  const gear = buildRerollCatalog(graph, data.value);
  return { ...gear, graph };
});
const priority = ref<PlanPriority>("materials");
const families = computed(() => {
  const groups = new Map<string, RecipeItem[]>();
  for (const item of catalog.value?.gear.values() ?? []) {
    const label = `T${item.tier} · ${item.name}`;
    const group = groups.get(label) ?? [];
    group.push(item);
    groups.set(label, group);
  }
  for (const group of groups.values()) group.sort((a, b) => raritySort(a.rarity, b.rarity));
  return groups;
});
const byName = new Intl.Collator(undefined, { numeric: true });
const options = computed(() =>
  [...families.value.keys()].sort(byName.compare),
);
const family = ref<string>();
const variants = computed(() => families.value.get(family.value ?? "") ?? []);
const target = ref<number>();
watch(variants, (items) => {
  target.value = items[0]?.id;
});
const basket = useLocalStorage<{ key: number; target: number; start: number; quantity: number }[]>(
  "bitcraft-hub@reroll-basket",
  [],
);
// The cost of supplying scrap is independent of which targets are in the basket.
const hasTargets = computed(() => basket.value.length > 0);
const supply = computed(() =>
  hasTargets.value && catalog.value && data.value
    ? buildScrapSources(catalog.value.graph, data.value, catalog.value, {
        recipes: recipePrefs.value,
        scrap: scrapPrefs.value,
      })
    : undefined,
);
function add() {
  if (target.value === undefined) return;
  const existing = basket.value.find(
    (line) => line.target === target.value && line.start === FROM_MATERIALS,
  );
  if (existing) existing.quantity = Math.max(1, Number(existing.quantity) + 1 || 1);
  else
    basket.value.push({
      key: Math.max(0, ...basket.value.map((line) => line.key)) + 1,
      target: target.value,
      start: FROM_MATERIALS,
      quantity: 1,
    });
}
function label(id: number) {
  const item = catalog.value?.gear.get(id);
  return item ? `T${item.tier} · ${item.name} (${item.rarity})` : `Item #${id}`;
}
const policies = computed(
  () =>
    new Map(
      catalog.value && supply.value
        ? [...new Set(basket.value.map((line) => line.target))].map(
            (id) =>
              [
                id,
                rerollPolicy(catalog.value!, id, {
                  priority: priority.value,
                  unitCost: supply.value!.unitCost,
                }),
              ] as const,
          )
        : [],
    ),
);
const lines = computed(() =>
  basket.value.map((line) => {
    const policy = policies.value.get(line.target);
    const starts = [...(policy?.keys() ?? [])]
      .filter((id) => id !== FROM_MATERIALS)
      .sort((a, b) => byName.compare(label(a), label(b)))
      .map((id) => ({ label: label(id), value: id }));
    starts.unshift({ label: "Craft from materials", value: FROM_MATERIALS });
    return { line, starts, steps: policy && estimateRerollLine(policy, line.start, line.quantity) };
  }),
);
const total = computed(() =>
  lines.value.length > 0 && supply.value && lines.value.every(({ steps }) => steps !== undefined)
    ? supplyBasketScrap(totalRerollBasket(lines.value.map(({ steps }) => steps!)), supply.value)
    : undefined,
);
function description(input: CraftingIngredient) {
  return (input.item_type === "Item" ? data.value?.item_desc : data.value?.cargo_desc)?.[
    input.item_id
  ];
}
const materials = computed(() =>
  (total.value?.materials ?? [])
    .map((input) => ({
      ...input,
      desc: description(input),
    }))
    .sort(
      (a, b) =>
        (a.desc?.tier ?? 0) - (b.desc?.tier ?? 0) ||
        (a.desc?.name ?? "").localeCompare(b.desc?.name ?? ""),
    ),
);
const count = new Intl.NumberFormat(undefined, { maximumFractionDigits: 2 });
const percent = new Intl.NumberFormat(undefined, { style: "percent", maximumFractionDigits: 3 });
function average(n: number) {
  return n > 0 && n < 0.01 ? "<0.01" : count.format(n);
}
function recipeLabel({ recipe, output }: { recipe: GraphRecipe; output: RecipeOutput }) {
  const inputs = recipe.ingredients
    .map(
      (i) => `${average(i.quantity)} × ${description(i)?.name ?? `${i.item_type} #${i.item_id}`}`,
    )
    .join(" + ");
  return `${inputs || "No inputs"} → ${average(output.expectedQuantity)} per run (avg.) · #${recipe.id}`;
}
function savedChoice(prefs: Record<string, number>, input: CraftingIngredient, active: number) {
  return prefs[itemKey(input.item_type, input.item_id)] === active ? active : -1;
}
function scrapOptions(input: CraftingIngredient) {
  return supply.value?.sourceOptions.get(itemKey(input.item_type, input.item_id)) ?? [];
}
</script>

<template>
  <UContainer class="space-y-6 py-8">
    <header>
      <NuxtLink to="/tools" class="text-sm text-primary hover:underline">Tools</NuxtLink>
      <h1 class="mt-2 text-3xl font-bold">Equipment reroll planner</h1>
      <p class="mt-2 text-muted">
        Pick your final tools and equipment. See when to tier up, when to reroll and which materials
        to gather.
      </p>
    </header>
    <UAlert
      v-if="status === 'error'"
      color="error"
      title="Couldn’t load recipes"
      :actions="[{ label: 'Retry', onClick: () => refresh() }]"
    />
    <p v-else-if="!catalog" role="status">Loading equipment recipes…</p>
    <UEmpty v-else-if="!options.length" title="No rerollable equipment found in the recipe data" />
    <template v-else>
      <UCard>
        <h2 class="mb-3 text-lg font-semibold">Add to basket</h2>
        <div class="flex flex-wrap items-end gap-3">
          <UFormField label="Tool or equipment" class="min-w-52 flex-1">
            <USelectMenu
              v-model="family"
              :items="options"
              virtualize
              placeholder="Search equipment…"
              aria-label="Tool or equipment"
              class="w-full"
            >
              <template #item-label="{ item }">
                <span :class="tierToTextClass(families.get(item)?.[0]?.tier)">{{ item }}</span>
              </template>
              <template v-if="family" #default>
                <span :class="tierToTextClass(variants[0]?.tier)">{{ family }}</span>
              </template>
            </USelectMenu>
          </UFormField>
          <UFormField label="Minimum rarity">
            <USelect
              v-model="target"
              :items="variants.map((v) => ({ label: v.rarity, value: v.id }))"
              :disabled="!variants.length"
              aria-label="Minimum rarity"
              class="min-w-36"
            />
          </UFormField>
          <UButton
            label="Add to basket"
            icon="i-lucide-plus"
            :disabled="target === undefined"
            @click="add"
          />
        </div>
      </UCard>
      <UEmpty
        v-if="!lines.length"
        title="Your basket is empty"
        description="Add a target above to see its reroll strategy and material estimate."
      />
      <template v-else>
        <section class="space-y-3">
          <h2 class="text-xl font-semibold">Your basket</h2>
          <UFormField label="Optimize each target for">
            <USelect
              v-model="priority"
              aria-label="Optimize each target for"
              :items="[
                { label: 'Fewest expected raw material units', value: 'materials' },
                { label: 'Fewest expected rerolls', value: 'rerolls' },
              ]"
            />
          </UFormField>
          <UButton
            v-if="Object.keys(recipePrefs).length || Object.keys(scrapPrefs).length"
            size="sm"
            variant="subtle"
            color="neutral"
            @click="
              recipePrefs = {};
              scrapPrefs = {};
            "
          >
            Reset all recipe choices
          </UButton>
          <p class="text-sm text-muted">
            Each copy starts from materials or from one piece you already own. A higher rarity at
            the requested tier also counts.
          </p>
          <UCard v-for="{ line, starts, steps } in lines" :key="line.key">
            <div class="flex flex-wrap items-end gap-3">
              <h3 class="min-w-48 flex-1 self-center font-semibold">
                <NuxtLink :to="`/items/Item/${line.target}`" class="hover:underline">
                  <BitcraftItemLabel
                    :item="catalog.gear.get(line.target)"
                    :fallback="label(line.target)"
                    :size="40"
                  />
                </NuxtLink>
              </h3>
              <UFormField label="Final quantity">
                <UInput
                  v-model.number="line.quantity"
                  type="number"
                  min="1"
                  step="1"
                  :aria-label="`Final quantity for ${label(line.target)}`"
                  class="w-24"
                />
              </UFormField>
              <UFormField label="Starting point per copy">
                <USelectMenu
                  v-model="line.start"
                  :items="starts"
                  value-key="value"
                  aria-label="Starting point per copy"
                >
                  <template #item-label="{ item }">
                    <BitcraftItemLabel
                      :item="catalog.gear.get(item.value)"
                      :fallback="item.label"
                    />
                  </template>
                  <template v-if="line.start !== FROM_MATERIALS" #default>
                    <BitcraftItemLabel
                      :item="catalog.gear.get(line.start)"
                      :fallback="label(line.start)"
                    />
                  </template>
                </USelectMenu>
              </UFormField>
              <UButton
                icon="i-lucide-trash-2"
                color="neutral"
                variant="ghost"
                :aria-label="`Remove ${label(line.target)}`"
                @click="basket = basket.filter((row) => row.key !== line.key)"
              />
            </div>
            <p
              v-if="!Number.isSafeInteger(line.quantity) || line.quantity < 1"
              class="mt-3 text-sm text-warning"
            >
              Enter a positive whole quantity.
            </p>
            <p v-else-if="!steps" class="mt-3 text-sm text-warning">
              No supported route from this starting point in the current recipes.
            </p>
            <p v-else-if="!steps.length" class="mt-3 text-sm text-success">
              Your starting equipment already meets this target.
            </p>
            <details v-else class="mt-4 text-sm">
              <summary class="cursor-pointer font-medium text-primary">
                Craft &amp; reroll strategy ·
                {{
                  average(
                    steps.reduce((n, s) => n + (s.move.recipe.kind === "recraft" ? s.runs : 0), 0),
                  )
                }}
                expected rerolls
              </summary>
              <p class="my-2 text-muted">
                Follow the row for the piece in hand after each drop. Average runs include the
                chance you reach that row.
              </p>
              <div class="overflow-x-auto">
                <table class="w-full text-left">
                  <thead class="text-muted">
                    <tr>
                      <th>Piece in hand</th>
                      <th>Do next</th>
                      <th>Possible results per run</th>
                      <th class="text-right">Avg. runs</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr
                      v-for="{ move, runs } in steps"
                      :key="move.recipe.id"
                      class="border-t border-default"
                    >
                      <td class="py-2 pr-3">
                        <span v-if="move.from === FROM_MATERIALS">Starting materials</span>
                        <BitcraftItemLabel
                          v-else
                          :item="catalog.gear.get(move.from)"
                          :fallback="label(move.from)"
                        />
                      </td>
                      <td class="pr-3">
                        {{ move.recipe.kind === "recraft" ? "Reroll" : "Craft" }}
                      </td>
                      <td class="py-2 pr-3">
                        <div v-for="drop in move.drops" :key="drop.id">
                          <BitcraftItemLabel
                            :item="catalog.gear.get(drop.id)"
                            :fallback="label(drop.id)"
                          />
                          · {{ percent.format(drop.p) }}
                        </div>
                      </td>
                      <td class="text-right tabular-nums">{{ average(runs) }}</td>
                    </tr>
                  </tbody>
                </table>
              </div>
            </details>
          </UCard>
        </section>
        <UCard>
          <h2 class="text-xl font-semibold">Basket estimate</h2>
          <p v-if="!total" class="mt-2 text-sm text-muted">
            Resolve the highlighted basket entries to see a complete estimate.
          </p>
          <template v-else>
            <div class="my-3 flex gap-2">
              <UBadge variant="soft">{{ average(total.crafts) }} equipment crafts</UBadge>
              <UBadge variant="soft">{{ average(total.rerolls) }} expected rerolls</UBadge>
            </div>
            <p class="text-sm text-muted">
              The estimate includes materials and processing fuel for your target equipment and the
              spares made for scrap. Routes compare raw ingredient counts, not market prices. Actual
              drops can vary.
            </p>
            <section v-if="total.batches.length" class="mt-4 space-y-2">
              <h3 class="font-semibold">Extra equipment to craft and scrap</h3>
              <p class="text-sm text-muted">
                Keep your target pieces. Craft these extras from materials, tier them up without
                rerolling, then scrap them. Quantities cover the basket’s average demand at the
                listed average yield, rounded up to whole pieces. Craft more if drops fall short.
              </p>
              <div
                v-for="{ scrap, source, pieces } in total.batches"
                :key="`${scrap.item_type}:${scrap.item_id}`"
                class="rounded-md border border-default p-3 text-sm"
              >
                <p class="font-semibold">
                  Craft and scrap {{ count.format(pieces) }} ×
                  <NuxtLink
                    :to="`/items/Item/${source.gearId}`"
                    class="text-primary hover:underline"
                    >{{ catalog.gear.get(source.gearId)?.name }}</NuxtLink
                  >
                </p>
                <p>
                  {{ average(scrap.quantity) }}
                  {{ description(scrap)?.name ?? `scrap #${scrap.item_id}` }}
                  needed · {{ average(source.yieldPerPiece) }} scrap per piece on average.
                </p>
                <UFormField
                  v-if="scrapOptions(scrap).length > 1"
                  label="Equipment to scrap"
                  class="mt-2"
                >
                  <USelectMenu
                    :model-value="savedChoice(scrapPrefs, scrap, source.gearId)"
                    :items="[
                      { label: 'Automatic (fewest raw material units per scrap)', value: -1 },
                      ...scrapOptions(scrap).map((s) => ({
                        label: `${catalog.gear.get(s.gearId)?.name ?? s.gearId} · ${average(s.yieldPerPiece)} scrap per piece (avg.)`,
                        value: s.gearId,
                      })),
                    ]"
                    value-key="value"
                    :aria-label="`Equipment to scrap for ${description(scrap)?.name ?? scrap.item_id}`"
                    @update:model-value="(value) => setPreference('scrap', scrap, value)"
                  />
                </UFormField>
                <details class="mt-1">
                  <summary class="cursor-pointer text-primary">
                    Crafting path and salvage yields
                  </summary>
                  <p class="mt-2">{{ source.tiers.join(" → ") }}</p>
                  <ul>
                    <li v-for="v in source.variants" :key="v.id">
                      {{ catalog.gear.get(v.id)?.rarity }}:
                      {{ percent.format(v.probability) }} chance · {{ average(v.yield) }} scrap
                    </li>
                  </ul>
                </details>
              </div>
            </section>
            <h3 class="mt-4 font-semibold">Raw materials to gather or obtain</h3>
            <p class="text-sm text-muted">
              Shared ingredients are pooled before sizing processing batches. Incidental byproducts
              are not deducted.
            </p>
            <ul class="mt-2 grid gap-x-8 sm:grid-cols-2">
              <li
                v-for="m in materials"
                :key="`${m.item_type}:${m.item_id}`"
                class="flex items-center justify-between gap-2 border-t border-default py-2 text-sm"
              >
                <NuxtLink :to="`/items/${m.item_type}/${m.item_id}`" class="hover:underline">
                  <BitcraftItemLabel
                    :item="m.desc"
                    :fallback="`${m.item_type} #${m.item_id}`"
                    :size="32"
                  />
                </NuxtLink>
                <span class="tabular-nums">{{ average(m.quantity) }}</span>
              </li>
            </ul>
            <p v-if="!materials.length" class="text-sm text-muted">
              No additional materials required.
            </p>
            <details v-if="total.processing.length" class="mt-4 text-sm">
              <summary class="cursor-pointer font-medium text-primary">
                Material processing breakdown &amp; recipe choices
              </summary>
              <p class="my-2 text-muted">
                Process these in order. The inputs below are already included in the gathering
                totals. Choose a recipe to use it everywhere in this basket, including spare gear.
                Select Automatic to let the planner choose again.
              </p>
              <div class="overflow-x-auto">
                <table class="w-full text-left">
                  <thead class="text-muted">
                    <tr>
                      <th>Make</th>
                      <th>Recipe runs</th>
                      <th>Recipe &amp; inputs (including fuel)</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr
                      v-for="step in total.processing"
                      :key="`${step.output.item_type}:${step.output.item_id}`"
                      class="border-t border-default"
                    >
                      <td class="py-2 pr-3">
                        <NuxtLink
                          :to="`/items/${step.output.item_type}/${step.output.item_id}`"
                          class="hover:underline"
                        >
                          <BitcraftItemLabel
                            :item="description(step.output)"
                            :fallback="`${step.output.item_type} #${step.output.item_id}`"
                          />
                        </NuxtLink>
                      </td>
                      <td class="pr-3 tabular-nums">{{ average(step.runs) }}</td>
                      <td class="py-2">
                        <USelectMenu
                          v-if="step.choices.length > 1"
                          :model-value="savedChoice(recipePrefs, step.output, step.recipeId)"
                          :items="[
                            { label: 'Automatic (fewest raw material units)', value: -1 },
                            ...step.choices.map((c) => ({
                              label: recipeLabel(c),
                              value: c.recipe.id,
                            })),
                          ]"
                          value-key="value"
                          class="mb-1 max-w-sm w-full"
                          :aria-label="`Processing recipe for ${description(step.output)?.name ?? step.output.item_id}`"
                          @update:model-value="
                            (value) => setPreference('recipe', step.output, value)
                          "
                        />
                        <div>
                          {{
                            step.inputs
                              .map(
                                (i) =>
                                  `${average(i.quantity)} × ${description(i)?.name ?? `${i.item_type} #${i.item_id}`}`,
                              )
                              .join(", ") || "—"
                          }}
                        </div>
                      </td>
                    </tr>
                  </tbody>
                </table>
              </div>
            </details>
          </template>
        </UCard>
      </template>
    </template>
  </UContainer>
</template>
