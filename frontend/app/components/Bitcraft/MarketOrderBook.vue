<script setup lang="ts">
import type { AuctionListingState } from "~/types/AuctionListingState";
import type { ItemOption } from "~/types/ItemOption";

const props = defineProps<{
  side: "Sell" | "Buy";
  orders: AuctionListingState[];
  options: Map<string, ItemOption>;
  claims?: Record<string, { name?: string }>;
  selectedKeys: string[];
}>();

const page = ref(1);
const pageSize = 6;
watch(
  () => props.selectedKeys,
  () => {
    page.value = 1;
  },
);
watch(
  () => props.orders.length,
  (length) => {
    page.value = Math.min(page.value, Math.max(1, Math.ceil(length / pageSize)));
  },
);
const rows = computed(() =>
  props.orders.slice((page.value - 1) * pageSize, page.value * pageSize).map((order) => ({
    ...order,
    item: props.options.get(`${order.item_type}:${order.item_id}`),
    claim: props.claims?.[String(order.claim_entity_id)]?.name || String(order.claim_entity_id),
  })),
);
</script>

<template>
  <UCard
    variant="subtle"
    :ui="{ header: 'p-3 sm:px-4', body: 'p-0 sm:p-0', footer: 'flex justify-center p-2' }"
  >
    <template #header>
      <h2 class="flex items-center gap-2 font-semibold text-highlighted">
        <UIcon
          :name="side === 'Sell' ? 'i-lucide-tag' : 'i-lucide-shopping-cart'"
          class="size-4"
          :class="side === 'Sell' ? 'text-warning' : 'text-info'"
        />
        {{ side }} orders
        <UBadge :color="side === 'Sell' ? 'warning' : 'info'" variant="soft">{{
          orders.length.toLocaleString()
        }}</UBadge>
      </h2>
    </template>
    <p v-if="!rows.length" class="p-5 text-center text-sm text-muted">
      No open {{ side.toLowerCase() }} orders
    </p>
    <div v-else class="@container overflow-x-auto">
      <table class="w-full text-left text-sm tabular-nums">
        <thead class="bg-elevated/50 text-xs whitespace-nowrap text-muted">
          <tr>
            <th v-if="selectedKeys.length > 1" class="hidden @lg:table-cell">Item</th>
            <th><span v-if="selectedKeys.length > 1" class="@lg:hidden">Item / </span>Claim</th>
            <th class="hidden @sm:table-cell">Region</th>
            <th class="text-right">Units</th>
            <th class="text-right">Coins / unit</th>
          </tr>
        </thead>
        <tbody class="divide-y divide-default">
          <tr v-for="order in rows" :key="String(order.entity_id)" class="hover:bg-elevated/60">
            <td
              v-if="selectedKeys.length > 1"
              class="hidden @lg:table-cell"
              :title="order.item?.label"
            >
              <div class="flex items-center gap-1">
                <BitcraftInventoryImg
                  v-if="order.item"
                  :item="order.item"
                  :width="20"
                  :height="20"
                  aria-hidden="true"
                />
                <span class="min-w-0">
                  <span class="block max-w-32 truncate">{{
                    order.item?.name || `#${order.item_id}`
                  }}</span>
                  <span class="block text-xs text-muted">{{ order.item?.rarity }}</span>
                </span>
              </div>
            </td>
            <td>
              <span
                v-if="selectedKeys.length > 1"
                :title="order.item?.label"
                class="block text-xs font-medium text-toned @lg:hidden"
                >{{ order.item?.name || `#${order.item_id}`
                }}<template v-if="order.item"> · {{ order.item.rarity }}</template></span
              >
              <NuxtLink
                :to="{ name: 'claims-id', params: { id: String(order.claim_entity_id) } }"
                class="block max-w-36 text-highlighted hover:underline @sm:truncate"
                :title="order.claim"
              >
                {{ order.claim
                }}<span class="text-xs text-muted @sm:hidden"> · R{{ order.region }}</span>
              </NuxtLink>
            </td>
            <td class="hidden text-muted @sm:table-cell">R{{ order.region }}</td>
            <td class="text-right">{{ order.quantity.toLocaleString() }}</td>
            <td class="text-right font-semibold text-highlighted">
              {{ order.price_threshold.toLocaleString() }}
            </td>
          </tr>
        </tbody>
      </table>
    </div>
    <template v-if="orders.length > pageSize" #footer>
      <UPagination
        v-model:page="page"
        size="xs"
        :sibling-count="1"
        :items-per-page="pageSize"
        :total="orders.length"
      />
    </template>
  </UCard>
</template>

<style scoped>
th,
td {
  padding: 0.5rem;
}
tr > :first-child {
  padding-left: 1rem;
}
tr > :last-child {
  padding-right: 1rem;
}
</style>
