<script setup lang="ts">
import { refDebounced } from "@vueuse/core";
import { iconAssetUrlName } from "~/composables/iconAssetName";
import { rarityToTextClass, tierToBorderClass, tierToTextClass } from "~/utils";
import type { AllInventoryStatsResponse } from "~/types/AllInventoryStatsResponse";
import type { MetaResponse } from "~/types/MetaResponse";
import type { ItemExpended } from "~/types/ItemExpended";

const itemsPage = ref(1);
const cargoPage = ref(1);
const pageSize = 20;

const tag = ref<string | null>(null);
const tier = ref<number | null>(null);
const rarity = ref<string | null>(null);
const route = useRoute();
const search = ref(typeof route.query.search === "string" ? route.query.search : "");
const debouncedSearch = refDebounced(search, 150);
const searchText = computed(() => debouncedSearch.value?.trim().toLocaleLowerCase() ?? "");
tag.value = (route.query.tag as string) ?? null;
rarity.value = (route.query.rarity as string) ?? null;

if (route.query.tier) {
  tier.value = parseInt(route.query.tier);
}

const { data, status } = await useLazyFetchMsPack<AllInventoryStatsResponse>(
  () => {
    return `/inventory/all_inventory_stats`;
  },
  {
    timeout: 15000,
    server: false,
  },
);

const { data: metaData } = await useLazyFetchMsPack<MetaResponse>(
  () => {
    return `/api/bitcraft/itemsAndCargo/meta`;
  },
  {
    timeout: 15000,
  },
);

const tagOptions = computed(() => {
  const tags = metaData.value?.tags ?? [];

  return [
    { label: "All tags", value: null },
    ...tags
      .filter((value: string) => value.length != 0)
      .map((value: string) => ({ label: value, value })),
  ];
});

const tierOptions = computed(() => {
  const tiers = metaData.value?.tiers ?? [];
  return [
    { label: "All tiers", value: null },
    ...tiers.map((value: number) => ({ label: `Tier ${value}`, value })),
  ];
});

const rarityOptions = computed(() => {
  const rarityOrder = ["Default", "Common", "Uncommon", "Rare", "Epic", "Legendary", "Mythic"];
  const rarities = new Set<string>();

  for (const rows of [data.value?.items, data.value?.cargo]) {
    for (const [, item] of rows ?? []) {
      if (item?.rarity) rarities.add(item.rarity);
    }
  }

  return [
    { label: "All rarities", value: null },
    ...rarityOrder.filter((value) => rarities.has(value)).map((value) => ({ label: value, value })),
  ];
});

type StockRow = AllInventoryStatsResponse["items"][number] | AllInventoryStatsResponse["cargo"][number];

function filterStock(rows: StockRow[] = []) {
  const term = searchText.value;
  const filtered: (StockRow & { 1: ItemExpended })[] = [];
  const preview = !term && !tag.value && tier.value == null && !rarity.value;
  for (const row of rows) {
    const item = row[1];
    if (!item || (tag.value && item.tag !== tag.value) ||
      (tier.value != null && item.tier !== tier.value) ||
      (rarity.value && item.rarity !== rarity.value)) continue;
    if (term && !item.name.toLocaleLowerCase().includes(term) &&
      !item.rarity.toLocaleLowerCase().includes(term)) continue;
    filtered.push(row as StockRow & { 1: ItemExpended });
    if (preview && filtered.length === 19) break;
  }
  return filtered;
}

const items = computed(() => filterStock(data.value?.items));
const cargo = computed(() => filterStock(data.value?.cargo));
const numberFormat = new Intl.NumberFormat();

const imageErrors = ref(new Set<number>());

const iconForItem = (item: ItemExpended | null) => {
  if (!item?.icon_asset_name) {
    return null;
  }

  const icon = iconAssetUrlName(item.icon_asset_name);
  return icon.show ? icon.url : null;
};
const currentItems = computed(() =>
  items.value.slice((itemsPage.value - 1) * pageSize, itemsPage.value * pageSize)
    .map((item) => ({ item, icon: iconForItem(item[1]) })),
);
const currentCargo = computed(() =>
  cargo.value.slice((cargoPage.value - 1) * pageSize, cargoPage.value * pageSize)
    .map((item) => ({ item, icon: iconForItem(item[1]) })),
);
watch([searchText, tag, tier, rarity], () => {
  itemsPage.value = 1;
  cargoPage.value = 1;
});
watch([currentItems, currentCargo], () => {
  const ids = new Set([...currentItems.value, ...currentCargo.value].map(({ item }) => item[1]?.id));
  for (const id of imageErrors.value) {
    if (!ids.has(id)) imageErrors.value.delete(id);
  }
});

const onImageError = (id: number) => {
  imageErrors.value.add(id);
};

const hasImageError = (id: number) => imageErrors.value.has(id);

useSeoMeta({
  title: () => `Inventory Stats`,
});
</script>

<template>
  <UContainer class="w-full max-w-none py-8">
    <div class="flex flex-col gap-6">
      <div class="flex flex-col gap-3">
        <div class="flex flex-col gap-1">
          <p class="text-xs uppercase tracking-[0.2em] text-gray-500 dark:text-gray-400">
            Inventory
          </p>
          <div class="flex flex-wrap items-end justify-between gap-3">
            <div>
              <h1 class="text-2xl font-semibold tracking-tight text-gray-900 dark:text-gray-100">
                Stats overview
              </h1>
              <p class="text-sm text-gray-600 dark:text-gray-300">
                Stock includes stored goods, Town Market sell listings, and Hex Coins held for buy orders.
                Requested quantities come from open orders and are separate from stock.
              </p>
            </div>
            <div
              class="flex items-center gap-2 rounded-full border border-gray-200 px-3 py-1 text-xs text-gray-600 shadow-sm dark:border-gray-800 dark:text-gray-300"
            >
              <span>Items</span>
              <span class="font-semibold text-gray-900 dark:text-gray-100">
                {{ numberFormat.format(data?.items.length ?? 0) }}
              </span>
              <span class="text-gray-400">/</span>
              <span>Cargo</span>
              <span class="font-semibold text-gray-900 dark:text-gray-100">
                {{ numberFormat.format(data?.cargo.length ?? 0) }}
              </span>
            </div>
          </div>
        </div>

        <div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-4">
          <UInput
            v-model="search"
            icon="i-lucide-search"
            placeholder="Search items or rarity"
            variant="outline"
          />
          <USelectMenu
            v-model="tag"
            :items="tagOptions"
            value-key="value"
            placeholder="All tags"
            aria-label="Filter by tag"
            virtualize
          />
          <USelect v-model="tier" :items="tierOptions" placeholder="All tiers" variant="outline" />
          <USelect
            v-model="rarity"
            :items="rarityOptions"
            placeholder="All rarities"
            variant="outline"
          />
        </div>
      </div>

      <UProgress v-if="!data && (status === 'idle' || status === 'pending')" color="neutral" />

      <template v-if="data">
        <div class="flex flex-col gap-6">
          <div class="flex items-center justify-between">
            <h2 class="text-lg font-semibold text-gray-900 dark:text-gray-100">Items</h2>
            <span class="text-sm text-gray-500 dark:text-gray-400">
              Showing {{ numberFormat.format(currentItems.length) }} of {{ numberFormat.format(items.length) }}
            </span>
          </div>
          <div class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4">
            <UCard
              v-for="{ item, icon } in currentItems"
              :key="`item:${item[1].id}`"
              :class="['border border-l-4', tierToBorderClass(item[1].tier)]"
            >
              <div class="flex flex-col gap-0">
                <div
                  class="flex items-center justify-between text-xs text-gray-500 dark:text-gray-400"
                >
                  <div class="flex items-center gap-1">
                    <span class="uppercase tracking-widest">Qty</span>
                    <span class="text-sm font-semibold text-gray-900 dark:text-gray-100">
                      {{ numberFormat.format(item[0]) }}
                    </span>
                  </div>
                  <span v-if="item[1].tier > 0" :class="tierToTextClass(item[1].tier)">
                    Tier {{ item[1].tier }}
                  </span>
                  <span v-if="item[1].tag">
                    {{ item[1].tag }}
                  </span>
                </div>
                <div class="flex items-center gap-2">
                  <picture v-if="icon && !hasImageError(item[1].id)">
                    <source :srcset="`${icon}.jxl`" type="image/jxl" />
                    <source :srcset="`${icon}.avif`" type="image/avif" />
                    <img
                      :src="`${icon}.webp`"
                      :alt="item[1].name"
                      class="h-9 w-9 rounded border border-gray-200 object-cover dark:border-gray-800"
                      loading="lazy"
                      @error="onImageError(item[1].id)"
                    />
                  </picture>
                  <div class="text-sm font-semibold text-gray-900 dark:text-gray-100">
                    {{ item[1].name }}
                  </div>
                </div>
                <div
                  class="text-xs uppercase tracking-widest"
                  :class="rarityToTextClass(item[1].rarity)"
                >
                  {{ item[1].rarity }}
                </div>
                <BitcraftInventoryStorageBreakdown :regions="item[2]" :stands="item[3]" :trades="item[4]" />
              </div>
            </UCard>
          </div>
          <UPagination v-if="items.length > pageSize" v-model:page="itemsPage" :total="items.length" :items-per-page="pageSize" class="self-center" />

          <div class="h-px bg-gray-200 dark:bg-gray-800"></div>

          <div class="flex items-center justify-between">
            <h2 class="text-lg font-semibold text-gray-900 dark:text-gray-100">Cargo</h2>
            <span class="text-sm text-gray-500 dark:text-gray-400">
              Showing {{ numberFormat.format(currentCargo.length) }} of {{ numberFormat.format(cargo.length) }}
            </span>
          </div>
          <div class="grid gap-2 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4">
            <UCard
              v-for="{ item, icon } in currentCargo"
              :key="`cargo:${item[1].id}`"
              :class="['border border-l-4', tierToBorderClass(item[1].tier)]"
            >
              <div class="flex flex-col gap-0">
                <div
                  class="flex items-center justify-between text-xs text-gray-500 dark:text-gray-400"
                >
                  <div class="flex items-center gap-1">
                    <span class="uppercase tracking-widest">Qty</span>
                    <span class="text-sm font-semibold text-gray-900 dark:text-gray-100">
                      {{ numberFormat.format(item[0]) }}
                    </span>
                  </div>
                  <span v-if="item[1].tier > 0" :class="tierToTextClass(item[1].tier)">
                    Tier {{ item[1].tier }}
                  </span>
                  <span v-if="item[1].tag">
                    {{ item[1].tag }}
                  </span>
                </div>
                <div class="flex items-center gap-2">
                  <picture v-if="icon && !hasImageError(item[1].id)">
                    <source :srcset="`${icon}.jxl`" type="image/jxl" />
                    <source :srcset="`${icon}.avif`" type="image/avif" />
                    <img
                      :src="`${icon}.webp`"
                      :alt="item[1].name"
                      class="h-9 w-9 rounded border border-gray-200 object-cover dark:border-gray-800"
                      loading="lazy"
                      @error="onImageError(item[1].id)"
                    />
                  </picture>
                  <div class="text-sm font-semibold text-gray-900 dark:text-gray-100">
                    {{ item[1].name }}
                  </div>
                </div>
                <div
                  class="text-xs uppercase tracking-widest"
                  :class="rarityToTextClass(item[1].rarity)"
                >
                  {{ item[1].rarity }}
                </div>
                <BitcraftInventoryStorageBreakdown :regions="item[2]" :stands="item[3]" :trades="item[4]" />
              </div>
            </UCard>
          </div>
          <UPagination v-if="cargo.length > pageSize" v-model:page="cargoPage" :total="cargo.length" :items-per-page="pageSize" class="self-center" />
        </div>
      </template>
      <template v-else>
        <UEmpty
          icon="i-lucide-package-search"
          title="No inventory stats"
          description="Try changing your search criteria."
        />
      </template>
    </div>
  </UContainer>
</template>
