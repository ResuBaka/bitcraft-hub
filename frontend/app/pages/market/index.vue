<script setup lang="ts">
import type { TreeItem as NuxtTreeItem } from "@nuxt/ui";
import { watchThrottled } from "@vueuse/shared";
import { registerWebsocketMessageHandler } from "~/composables/websocket";
import type { AuctionListingState } from "~/types/AuctionListingState";
import type { ItemOption } from "~/types/ItemOption";
import type { MarketItemCargoDescResponse } from "~/types/MarketItemCargoDescResponse";
import type { MarketOrderStats } from "~/types/MarketOrderStats";
import type { MarketOrderStatsResponse } from "~/types/MarketOrderStatsResponse";
import type { MarketOrdersResponse } from "~/types/MarketOrdersResponse";
import { raritySort, rarityToTextClass, tierToTextClass, useDelayedPending } from "~/utils";

type PreparedItemOption = ItemOption & { searchLabel: string };
type ItemGroup = { tag: string; items: PreparedItemOption[] };
type OrderCounts = { buy: number; sell: number; total: number };
type ClaimSummary = {
  entity_id?: bigint | number | string;
  name?: string;
  location?: unknown;
};
type MarketTreeGroupNode = NuxtTreeItem & {
  kind: "group";
  key: string;
  label: string;
  count: number;
  children: MarketTreeNode[];
};
type MarketTreeItemNode = NuxtTreeItem & {
  kind: "item";
  key: string;
  label: string;
  option: PreparedItemOption;
  stats?: MarketOrderStats;
  onSelect?: (event: Event) => void;
};
type MarketTreeNode = MarketTreeGroupNode | MarketTreeItemNode;

const createEmptyMarketOrders = (): MarketOrdersResponse => ({
  buy_orders: {},
  sell_orders: {},
});

const search = ref<string>("");
const selectedItemKeys = ref<string[]>([]);
const starredKeys = ref<string[]>([]);
const filterHasBuyOrders = ref(false);
const filterHasSellOrders = ref(false);
const STAR_STORAGE_KEY = "bitcraft.market.starred-item-keys.v1";

const route = useRoute();
const router = useRouter();

if (typeof route.query.search === "string") {
  search.value = route.query.search;
}

if (route.query.items) {
  selectedItemKeys.value = String(route.query.items)
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean);
}

if (import.meta.client) {
  try {
    const raw = localStorage.getItem(STAR_STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) {
        starredKeys.value = parsed.filter((value): value is string => typeof value === "string");
      }
    }
  } catch {
    starredKeys.value = [];
  }
}

const { data: itemOptions, error: itemsError } =
  await useLazyFetchMsPack<MarketItemCargoDescResponse>(
    () => {
      return `/market/item_cargo_desc`;
    },
    { deep: false, server: false },
  );

const { data: marketStatsData, pending: marketStatsPending } =
  await useLazyFetchMsPack<MarketOrderStatsResponse>(
    () => {
      return `/market`;
    },
    { deep: false, server: false },
  );

const {
  data: selectedMarketOrdersData,
  status: ordersStatus,
  error: ordersError,
} = useActiveFetchMsPack<MarketOrdersResponse>(
  "market:selected-orders",
  () => selectedItemKeys.value.length > 0,
  () => "/market/orders",
  {
    deep: false,
    query: computed(() => ({ items: selectedItemKeys.value.join(",") })),
  },
);

const selectedOrdersPending = computed(
  () =>
    selectedItemKeys.value.length > 0 &&
    (ordersStatus.value === "idle" || ordersStatus.value === "pending"),
);
const showPending = useDelayedPending(selectedOrdersPending, 150);

const marketOrders = shallowRef<MarketOrdersResponse>(createEmptyMarketOrders());
const itemGroups = shallowRef<ItemGroup[]>([]);
const itemOptionByKey = shallowRef(new Map<string, PreparedItemOption>());
const itemTagByKey = shallowRef(new Map<string, string>());
const openGroupTags = ref<string[]>([]);

watch(
  selectedMarketOrdersData,
  (value) => {
    marketOrders.value = value ?? createEmptyMarketOrders();
  },
  { immediate: true },
);

watch(
  itemOptions,
  (response) => {
    if (!response) {
      itemGroups.value = [];
      itemOptionByKey.value = new Map();
      itemTagByKey.value = new Map();
      return;
    }

    const groups: ItemGroup[] = [];
    const options = new Map<string, PreparedItemOption>();
    const tagsByKey = new Map<string, string>();

    for (const defaultTag in response.items_grouped) {
      const rawItems = response.items_grouped[defaultTag];
      if (!Array.isArray(rawItems) || rawItems.length === 0) {
        continue;
      }

      const normalizedItems: PreparedItemOption[] = [];

      for (const rawItem of rawItems) {
        const normalizedItem = {
          ...rawItem,
          tag: rawItem.tag || defaultTag,
          searchLabel: rawItem.label.toLowerCase(),
        } satisfies PreparedItemOption;

        normalizedItems.push(normalizedItem);
        options.set(normalizedItem.key, normalizedItem);
        tagsByKey.set(normalizedItem.key, `group:${normalizedItem.tag || defaultTag || "Other"}`);
      }

      normalizedItems.sort((a, b) => {
        if (a.tier !== b.tier) {
          return a.tier - b.tier;
        }

        if (a.rarity !== b.rarity) {
          return raritySort(a.rarity, b.rarity);
        }

        return a.label.localeCompare(b.label);
      });

      groups.push({ tag: defaultTag || "Other", items: normalizedItems });
    }

    groups.sort((a, b) => a.tag.localeCompare(b.tag));

    itemGroups.value = groups;
    itemOptionByKey.value = options;
    itemTagByKey.value = tagsByKey;
  },
  { immediate: true },
);

const getOrderCounts = (key: string) => {
  return marketStatsData.value?.order_counts[key];
};

const treeItems = computed(() => {
  if (!itemGroups.value.length) {
    return [] as MarketTreeGroupNode[];
  }

  const starredGroups: MarketTreeGroupNode[] = [];
  const starredItems: MarketTreeItemNode[] = [];
  const grouped: MarketTreeGroupNode[] = [];
  const term = search.value.trim().toLowerCase();
  const hasBuyFilter = filterHasBuyOrders.value;
  const hasSellFilter = filterHasSellOrders.value;

  for (const group of itemGroups.value) {
    const filteredItems: MarketTreeItemNode[] = [];
    const matchesGroup = group.tag.toLowerCase().includes(term);

    for (const option of group.items) {
      const stats = getOrderCounts(option.key);
      const matchesSearch = matchesGroup || option.searchLabel.includes(term);

      if (!matchesSearch) {
        continue;
      }

      if (hasBuyFilter || hasSellFilter) {
        const hasBuy = Number(stats?.buy ?? 0) > 0;
        const hasSell = Number(stats?.sell ?? 0) > 0;

        if (hasBuyFilter && hasSellFilter) {
          if (!hasBuy && !hasSell) {
            continue;
          }
        } else if (hasBuyFilter) {
          if (!hasBuy) {
            continue;
          }
        } else if (!hasSell) {
          continue;
        }
      }

      const itemNode: MarketTreeItemNode = {
        kind: "item",
        key: option.key,
        label: option.name,
        option,
        stats,
        onSelect: (event: Event) => {
          event.preventDefault();
          toggleItem(option.key);
        },
      };

      if (starredKeys.value.includes(option.key)) {
        starredItems.push(itemNode);
        continue;
      }

      filteredItems.push(itemNode);
    }

    if (filteredItems.length) {
      const groupNode: MarketTreeGroupNode = {
        kind: "group",
        key: `group:${group.tag}`,
        label: group.tag === "?" ? "Uncategorized" : group.tag,
        count: filteredItems.length,
        tag: group.tag,
        children: filteredItems,
        onSelect: (event: Event) => event.preventDefault(),
      };

      if (starredKeys.value.includes(groupNode.key)) {
        starredGroups.push(groupNode);
        continue;
      }

      grouped.push(groupNode);
    }
  }

  const result: MarketTreeGroupNode[] = [];

  if (starredGroups.length) {
    result.push(...starredGroups);
  }

  if (starredItems.length) {
    result.push({
      kind: "group",
      key: "group:Star",
      label: "Starred items",
      count: starredItems.length,
      tag: "Star",
      children: starredItems,
      onSelect: (event: Event) => event.preventDefault(),
    });
  }

  result.push(...grouped);

  return result;
});

const collapsedSearchGroups = ref<string[]>([]);
watch(search, () => {
  collapsedSearchGroups.value = [];
});
const expandedTreeKeys = computed(() => {
  if (search.value.trim().length > 0) {
    return treeItems.value
      .map((item) => item.key)
      .filter((key) => !collapsedSearchGroups.value.includes(key));
  }

  return openGroupTags.value;
});

const matchCount = computed(() => treeItems.value.reduce((sum, item) => sum + item.count, 0));
const browseOpen = ref(Boolean(search.value));
const itemTree = useTemplateRef("item-tree");
watch([search, filterHasBuyOrders, filterHasSellOrders], () => {
  itemTree.value?.$el?.scrollTo(0, 0);
});

function resetFilters() {
  search.value = "";
  filterHasBuyOrders.value = false;
  filterHasSellOrders.value = false;
}

function viewSalesItem(key: string) {
  selectedItemKeys.value = [key];
  browseOpen.value = false;
  window.scrollTo({ top: 0 });
}

function summarizeOrders(orders: AuctionListingState[] = []) {
  if (!orders.length) return { count: 0, price: "—" };
  const prices = orders.map((order) => order.price_threshold);
  const low = Math.min(...prices);
  const high = Math.max(...prices);
  return {
    count: orders.length,
    price:
      low === high ? low.toLocaleString() : `${low.toLocaleString()} – ${high.toLocaleString()}`,
  };
}

const selectedItems = computed(() =>
  selectedItemKeys.value.flatMap((key) => {
    const item = itemOptionByKey.value.get(key);
    if (!item) return [];
    return [
      {
        ...item,
        Sell: summarizeOrders(marketOrders.value.sell_orders[key]),
        Buy: summarizeOrders(marketOrders.value.buy_orders[key]),
      },
    ];
  }),
);

const selectedTreeItems = computed<MarketTreeItemNode[]>(() =>
  selectedItems.value.map((option) => ({
    kind: "item",
    key: option.key,
    label: option.name,
    option,
  })),
);

watch(
  [selectedItemKeys, itemTagByKey],
  ([keys]) => {
    if (!keys.length) {
      return;
    }

    const nextTags = new Set(openGroupTags.value);

    for (const key of keys) {
      const tag = starredKeys.value.includes(key) ? "group:Star" : itemTagByKey.value.get(key);
      if (tag) {
        nextTags.add(tag);
      }
    }

    if (nextTags.size !== openGroupTags.value.length) {
      openGroupTags.value = [...nextTags];
    }
  },
  { immediate: true },
);

const upsertOrder = (book: keyof MarketOrdersResponse, message: AuctionListingState) => {
  const key = `${message.item_type}:${message.item_id}`;
  if (!selectedItemKeys.value.includes(key)) {
    return;
  }

  const currentMarketOrders = marketOrders.value;
  if (!currentMarketOrders) {
    return;
  }

  const orderBook = currentMarketOrders[book];
  const countDelta: OrderCounts =
    book === "buy_orders" ? { buy: 1, sell: 0, total: 1 } : { buy: 0, sell: 1, total: 1 };

  if (!orderBook[key]) {
    orderBook[key] = [message];
    marketStatsData.value.order_counts[key] = {
      buy: countDelta.buy,
      sell: countDelta.sell,
      total: 1,
      buy_price_highest: null,
      buy_price_lowest: null,
      buy_amount_lowest: null,
      buy_amount_highest: null,
      sell_price_highest: null,
      sell_price_lowest: null,
      sell_amount_lowest: null,
      sell_amount_highest: null,
    };
  } else {
    const index = orderBook[key].findIndex((order) => order.entity_id === message.entity_id);

    if (index > -1) {
      orderBook[key][index] = message;
    } else {
      orderBook[key].push(message);

      const existing = marketStatsData.value?.order_counts[key];
      marketStatsData.value.order_counts[key] = {
        buy: (existing?.buy ?? 0) + countDelta.buy,
        sell: (existing?.sell ?? 0) + countDelta.sell,
        total: (existing?.total ?? 0) + 1,
        buy_price_highest: existing?.buy_price_highest ?? null,
        buy_price_lowest: existing?.buy_price_lowest ?? null,
        buy_amount_lowest: existing?.buy_amount_lowest ?? null,
        buy_amount_highest: existing?.buy_amount_highest ?? null,
        sell_price_highest: existing?.sell_price_highest ?? null,
        sell_price_lowest: existing?.sell_price_lowest ?? null,
        sell_amount_lowest: existing?.sell_amount_lowest ?? null,
        sell_amount_highest: existing?.sell_amount_highest ?? null,
      };
    }
  }

  triggerRef(marketOrders);
  triggerRef(marketStatsData);
};

const removeOrder = (book: keyof MarketOrdersResponse, message: AuctionListingState) => {
  const key = `${message.item_type}:${message.item_id}`;
  if (!selectedItemKeys.value.includes(key)) {
    return;
  }

  const currentMarketOrders = marketOrders.value;
  if (!currentMarketOrders) {
    return;
  }

  const orderBook = currentMarketOrders[book];

  if (!orderBook[key]) {
    return;
  }

  const index = orderBook[key].findIndex((order) => order.entity_id === message.entity_id);

  if (index > -1) {
    orderBook[key].splice(index, 1);

    if (orderBook[key].length === 0) {
      delete orderBook[key];
    }

    const existing = marketStatsData?.value.order_counts[key];
    if (existing) {
      const nextBuy = book === "buy_orders" ? Math.max(0, existing.buy - 1) : existing.buy;
      const nextSell = book === "sell_orders" ? Math.max(0, existing.sell - 1) : existing.sell;
      const nextTotal = nextBuy + nextSell;

      if (nextTotal === 0) {
        delete marketStatsData.value.order_counts[key];
      } else {
        marketStatsData.value.order_counts[key] = {
          buy: nextBuy,
          sell: nextSell,
          total: nextTotal,
          buy_price_highest: existing.buy_price_highest,
          buy_price_lowest: existing.buy_price_lowest,
          buy_amount_lowest: existing.buy_amount_lowest,
          buy_amount_highest: existing.buy_amount_highest,
          sell_price_highest: existing.sell_price_highest,
          sell_price_lowest: existing.sell_price_lowest,
          sell_amount_lowest: existing.sell_amount_lowest,
          sell_amount_highest: existing.sell_amount_highest,
        };
      }
    }

    triggerRef(marketOrders);
    triggerRef(marketStatsData);
  }
};

registerWebsocketMessageHandler("InsertBuyOrder", ["insert_buy_order"], (message) => {
  upsertOrder("buy_orders", message);
});

registerWebsocketMessageHandler("UpdateBuyOrder", ["update_buy_order"], (message) => {
  upsertOrder("buy_orders", message);
});

registerWebsocketMessageHandler("RemoveBuyOrder", ["remove_buy_order"], (message) => {
  removeOrder("buy_orders", message);
});

registerWebsocketMessageHandler("InsertSellOrder", ["insert_sell_order"], (message) => {
  upsertOrder("sell_orders", message);
});

registerWebsocketMessageHandler("UpdateSellOrder", ["update_sell_order"], (message) => {
  upsertOrder("sell_orders", message);
});

registerWebsocketMessageHandler("RemoveSellOrder", ["remove_sell_order"], (message) => {
  removeOrder("sell_orders", message);
});

watchThrottled(
  () => [search.value, selectedItemKeys.value.join(",")],
  () => {
    const currentSearch = typeof route.query.search === "string" ? route.query.search : "";
    const currentItems = typeof route.query.items === "string" ? route.query.items : "";
    const nextSearch = search.value;
    const nextItems = selectedItemKeys.value.join(",");

    if (currentSearch === nextSearch && currentItems === nextItems) {
      return;
    }

    const query: Record<string, string> = {};

    if (nextSearch) {
      query.search = nextSearch;
    }

    if (nextItems) {
      query.items = nextItems;
    }

    router.replace({ query });
  },
  { throttle: 150 },
);

const sellOrders = computed(() => {
  if (selectedItemKeys.value.length === 0) {
    return [];
  }

  const orders: AuctionListingState[] = [];

  for (const key of selectedItemKeys.value) {
    const itemOrders = marketOrders.value.sell_orders[key];
    if (itemOrders?.length) {
      orders.push(...itemOrders);
    }
  }

  return orders.sort((a, b) => a.price_threshold - b.price_threshold);
});

const buyOrders = computed(() => {
  if (selectedItemKeys.value.length === 0) {
    return [];
  }

  const orders: AuctionListingState[] = [];

  for (const key of selectedItemKeys.value) {
    const itemOrders = marketOrders.value.buy_orders[key];
    if (itemOrders?.length) {
      orders.push(...itemOrders);
    }
  }

  return orders.sort((a, b) => b.price_threshold - a.price_threshold);
});

const { data: claimNames } = useActiveFetchMsPack<Record<string, ClaimSummary>>(
  "market:claim-names",
  () => selectedItemKeys.value.length > 0,
  () => `/claims/names`,
);

const toggleItem = (key: string) => {
  if (selectedItemKeys.value.includes(key)) {
    selectedItemKeys.value = selectedItemKeys.value.filter((value) => value !== key);
    return;
  }

  selectedItemKeys.value = [...selectedItemKeys.value, key];
};

const isStarred = (key: string) => {
  return starredKeys.value.includes(key);
};

const toggleStar = (key: string) => {
  if (isStarred(key)) {
    starredKeys.value = starredKeys.value.filter((value) => value !== key);
    return;
  }

  starredKeys.value = [...starredKeys.value, key];
};

const handleTreeExpanded = (keys: string[]) => {
  if (search.value.trim().length > 0) {
    const expanded = new Set(keys);
    collapsedSearchGroups.value = treeItems.value
      .map((item) => item.key)
      .filter((key) => !expanded.has(key));
    return;
  }

  openGroupTags.value = keys;
};

watch(
  starredKeys,
  (value) => {
    if (!import.meta.client) return;
    localStorage.setItem(STAR_STORAGE_KEY, JSON.stringify(value));
  },
  { deep: false },
);

useSeoMeta({
  title: "Marketplace",
  description: "Live Bitcraft market orders, completed sales and price history",
});
</script>

<template>
  <UContainer class="w-full max-w-none py-5 sm:py-6">
    <div class="mb-5 flex items-center gap-3">
      <div
        class="grid size-11 shrink-0 place-items-center rounded-xl bg-teal-500/10 text-teal-700 dark:text-teal-400"
      >
        <UIcon name="i-lucide-store" class="size-6" />
      </div>
      <div>
        <h1 class="text-2xl font-semibold tracking-tight text-highlighted">Marketplace</h1>
        <p class="text-sm text-muted">Select items to compare open orders and completed sales.</p>
      </div>
    </div>

    <div
      class="grid items-start gap-5 lg:grid-cols-[19rem_minmax(0,1fr)] 2xl:grid-cols-[21rem_minmax(0,1fr)]"
    >
      <UCard variant="subtle" class="min-w-0 lg:sticky lg:top-20" :ui="{ body: 'p-0 sm:p-0' }">
        <div class="flex flex-col gap-3 p-4">
          <div class="flex items-center justify-between gap-2">
            <h2 class="flex items-center gap-2 font-semibold text-highlighted">
              Browse items
              <UBadge color="neutral" variant="subtle" size="sm">{{
                matchCount.toLocaleString()
              }}</UBadge>
            </h2>
            <UButton
              class="lg:hidden"
              size="sm"
              color="neutral"
              variant="ghost"
              :icon="browseOpen ? 'i-lucide-chevron-up' : 'i-lucide-chevron-down'"
              :aria-expanded="browseOpen"
              @click="browseOpen = !browseOpen"
            >
              {{ browseOpen ? "Hide" : "Show" }}
            </UButton>
          </div>
          <UInput
            v-model="search"
            icon="i-lucide-search"
            placeholder="Search items and cargo"
            aria-label="Search items and cargo"
            class="w-full"
            size="lg"
            @focus="browseOpen = true"
          >
            <template v-if="search" #trailing>
              <UButton
                size="xs"
                color="neutral"
                variant="ghost"
                icon="i-lucide-x"
                aria-label="Clear search"
                @click="search = ''"
              />
            </template>
          </UInput>
          <div class="grid-cols-2 gap-2 lg:grid" :class="browseOpen ? 'grid' : 'hidden'">
            <UButton
              size="sm"
              block
              icon="i-lucide-shopping-cart"
              :color="filterHasBuyOrders ? 'info' : 'neutral'"
              :variant="filterHasBuyOrders ? 'subtle' : 'outline'"
              :aria-pressed="filterHasBuyOrders"
              @click="filterHasBuyOrders = !filterHasBuyOrders"
            >
              Buy orders
            </UButton>
            <UButton
              size="sm"
              block
              icon="i-lucide-tag"
              :color="filterHasSellOrders ? 'warning' : 'neutral'"
              :variant="filterHasSellOrders ? 'subtle' : 'outline'"
              :aria-pressed="filterHasSellOrders"
              @click="filterHasSellOrders = !filterHasSellOrders"
            >
              Sell orders
            </UButton>
          </div>
        </div>

        <div class="border-t border-default p-1.5 lg:block" :class="{ hidden: !browseOpen }">
          <p v-if="itemsError" role="alert" class="p-3 text-sm text-muted">Could not load items.</p>
          <USkeleton
            v-else-if="
              !itemOptions || (marketStatsPending && (filterHasBuyOrders || filterHasSellOrders))
            "
            class="h-52"
            aria-label="Loading items"
          />
          <UTree
            v-else-if="treeItems.length"
            ref="item-tree"
            aria-label="Items and cargo"
            class="max-h-[40dvh] overflow-x-hidden overscroll-contain lg:max-h-[max(14rem,calc(100dvh-20rem))]"
            :as="{ link: 'div' }"
            :ui="{
              link: 'h-[46px] cursor-pointer gap-2 px-2 py-1 text-left hover:before:bg-elevated data-selected:before:bg-teal-500/10',
            }"
            :items="treeItems as MarketTreeNode[]"
            :model-value="selectedTreeItems"
            :expanded="expandedTreeKeys"
            :get-key="(item) => item.key"
            multiple
            color="neutral"
            selection-behavior="toggle"
            :virtualize="{ estimateSize: 46, overscan: 12 }"
            @update:expanded="handleTreeExpanded"
          >
            <template #item="{ item, selected, expanded }">
              <template v-if="item.kind === 'group'">
                <UIcon
                  name="i-lucide-chevron-right"
                  class="size-4 shrink-0 text-muted"
                  :class="{ 'rotate-90': expanded }"
                />
                <span class="min-w-0 flex-1 truncate font-medium" :title="item.label">{{
                  item.label
                }}</span>
                <span class="text-xs tabular-nums text-muted">{{ item.count }}</span>
              </template>
              <template v-else>
                <BitcraftInventoryImg
                  :key="item.key"
                  :item="item.option"
                  :width="28"
                  :height="28"
                  class="size-7 shrink-0"
                  aria-hidden="true"
                />
                <span class="min-w-0 flex-1" :title="item.option.label">
                  <span class="block truncate font-medium">{{ item.label }}</span>
                  <span
                    class="flex items-center gap-1.5 text-xs text-muted whitespace-nowrap overflow-hidden"
                  >
                    <span v-if="item.option.tier > 0" :class="tierToTextClass(item.option.tier)"
                      >T{{ item.option.tier }}</span
                    >
                    <span
                      :class="
                        item.option.rarity !== 'Common' && rarityToTextClass(item.option.rarity)
                      "
                      >{{ item.option.rarity }}</span
                    >
                    <span v-if="item.stats?.total"
                      >· {{ item.stats.total.toLocaleString() }}
                      {{ Number(item.stats.total) === 1 ? "order" : "orders" }}</span
                    >
                  </span>
                </span>
                <UIcon
                  v-if="selected"
                  name="i-lucide-check"
                  class="size-4 shrink-0 text-teal-600 dark:text-teal-400"
                />
              </template>
              <UButton
                v-if="item.key !== 'group:Star'"
                size="sm"
                variant="ghost"
                :color="isStarred(item.key) ? 'warning' : 'neutral'"
                :class="isStarred(item.key) ? '' : 'text-dimmed hover:text-warning'"
                :icon="isStarred(item.key) ? 'i-mdi-star' : 'i-lucide-star'"
                :aria-label="`${isStarred(item.key) ? 'Unstar' : 'Star'} ${item.label}`"
                :aria-pressed="isStarred(item.key)"
                @click.stop="toggleStar(item.key)"
              />
            </template>
          </UTree>
          <div v-else class="space-y-2 py-6 text-center">
            <p class="text-sm text-muted">No matching items</p>
            <UButton variant="outline" color="neutral" size="sm" @click="resetFilters"
              >Clear filters</UButton
            >
          </div>
        </div>
      </UCard>

      <div class="min-w-0 space-y-5">
        <template v-if="selectedItemKeys.length">
          <UCard variant="subtle" :ui="{ body: 'p-3 sm:p-4' }">
            <div class="mb-2 flex items-center justify-between">
              <h2 class="font-semibold text-highlighted">
                Selected items · {{ selectedItemKeys.length }}
              </h2>
              <UButton
                size="sm"
                color="neutral"
                variant="ghost"
                icon="i-lucide-x"
                @click="selectedItemKeys = []"
                >Clear all</UButton
              >
            </div>
            <div class="divide-y divide-default">
              <div
                v-for="item in selectedItems"
                :key="item.key"
                class="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-2 py-2 sm:grid-cols-[minmax(0,1fr)_auto_auto] sm:gap-4"
              >
                <div class="flex min-w-0 items-center gap-2">
                  <BitcraftInventoryImg
                    :item="item"
                    :width="32"
                    :height="32"
                    class="size-8 shrink-0"
                    aria-hidden="true"
                  />
                  <div class="min-w-0">
                    <p class="truncate text-sm font-semibold text-highlighted" :title="item.name">
                      {{ item.name }}
                    </p>
                    <p class="text-xs text-muted">
                      <template v-if="item.tier > 0">T{{ item.tier }} · </template>{{ item.rarity }}
                    </p>
                  </div>
                </div>
                <div
                  v-if="ordersStatus === 'success'"
                  class="col-span-2 grid grid-cols-2 gap-4 text-xs tabular-nums sm:col-span-1 sm:gap-6"
                >
                  <div v-for="side in ['Sell', 'Buy'] as const" :key="side" class="sm:min-w-36">
                    <p class="font-medium" :class="side === 'Sell' ? 'text-warning' : 'text-info'">
                      {{ side }} · {{ item[side].count.toLocaleString() }}
                      {{ item[side].count === 1 ? "order" : "orders" }}
                    </p>
                    <p class="text-sm text-highlighted">
                      {{ item[side].price }}
                      <span v-if="item[side].count" class="text-xs text-muted">coins / unit</span>
                    </p>
                  </div>
                </div>
                <UButton
                  color="neutral"
                  variant="ghost"
                  size="sm"
                  icon="i-lucide-x"
                  class="col-start-2 row-start-1 sm:col-auto sm:row-auto"
                  :aria-label="`Remove ${item.name}`"
                  @click="toggleItem(item.key)"
                />
              </div>
            </div>
          </UCard>
          <UProgress v-if="showPending" color="neutral" aria-label="Loading orders" />
          <p v-if="ordersError" role="alert" class="text-sm text-muted">
            Could not load open orders.
          </p>
          <div v-else-if="ordersStatus === 'success'" class="grid gap-4 xl:grid-cols-2">
            <BitcraftMarketOrderBook
              v-for="side in ['Sell', 'Buy'] as const"
              :key="side"
              :side="side"
              :orders="side === 'Sell' ? sellOrders : buyOrders"
              :options="itemOptionByKey"
              :claims="claimNames"
              :selected-keys="selectedItemKeys"
            />
          </div>
        </template>

        <BitcraftMarketSalesHistory
          :selected-keys="selectedItemKeys"
          :options="itemOptionByKey"
          @select="viewSalesItem"
        />
      </div>
    </div>
  </UContainer>
</template>
