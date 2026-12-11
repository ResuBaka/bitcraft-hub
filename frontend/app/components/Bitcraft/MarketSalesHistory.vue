<script setup lang="ts">
import type { TableColumn } from "@nuxt/ui";
import type { ItemOption } from "~/types/ItemOption";
import type { MarketSale } from "~/types/MarketSale";
import type { MarketSalesHistory } from "~/types/MarketSalesHistory";

const props = defineProps<{ selectedKeys: string[]; options: Map<string, ItemOption> }>();
defineEmits<{ select: [key: string] }>();

const today = new Date().toISOString().slice(0, 10);
const end = ref(today);
const page = ref(1);
const items = computed(() => props.selectedKeys.join(","));
watch([end, items], () => {
  page.value = 1;
});

function moveWeek(offset: number) {
  const date = new Date(end.value);
  date.setUTCDate(date.getUTCDate() + 7 * offset);
  const next = date.toISOString().slice(0, 10);
  end.value = next > today ? today : next;
}

const { data, status, refresh } = useActiveFetchMsPack<MarketSalesHistory>(
  "market:sales-history",
  () => Boolean(end.value),
  () => "/market/sales",
  {
    deep: false,
    query: computed(() => ({ end: end.value, items: items.value, page: page.value })),
  },
);

const total = computed(
  () => data.value?.daily.reduce((sum, day) => sum + Number(day.trades), 0) ?? 0,
);
const itemKey = (sale: MarketSale) => `${sale.item_type}:${sale.item_id}`;
const wide = { class: { th: "hidden @3xl:table-cell", td: "hidden @3xl:table-cell" } };
const numeric = {
  class: {
    th: "hidden text-right @3xl:table-cell",
    td: "hidden text-right tabular-nums @3xl:table-cell",
  },
};
const saleColumns: TableColumn<MarketSale>[] = [
  { accessorKey: "item_id", header: "Item" },
  { accessorKey: "listing_type", header: "Filled", meta: wide },
  { accessorKey: "region", header: "Region", meta: wide },
  { accessorKey: "quantity", header: "Units", meta: numeric },
  { accessorKey: "unit_price", header: "Coins / unit", meta: numeric },
  {
    accessorKey: "coins",
    header: "Total coins",
    meta: { class: { th: "text-right", td: "text-right tabular-nums" } },
  },
  { accessorKey: "timestamp", header: "Time (UTC)", meta: numeric },
];
const formatTime = new Intl.DateTimeFormat(undefined, {
  timeZone: "UTC",
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hourCycle: "h23",
});
</script>

<template>
  <UCard variant="subtle" :ui="{ body: 'space-y-4 sm:p-5' }">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <div>
        <h2 class="text-lg font-semibold text-highlighted">Trading volume</h2>
        <p class="text-sm text-muted">
          {{
            selectedKeys.length === 1
              ? options.get(selectedKeys[0])?.name || "Selected item"
              : selectedKeys.length
                ? `${selectedKeys.length} selected items`
                : "All items and cargo"
          }}
          · All regions
        </p>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <label for="market-week" class="w-full text-xs font-medium text-muted sm:w-auto"
          >Week ending (UTC)</label
        >
        <UFieldGroup>
          <UButton
            color="neutral"
            variant="outline"
            icon="i-lucide-chevron-left"
            aria-label="Previous week"
            :disabled="!end"
            @click="moveWeek(-1)"
          />
          <UInput id="market-week" v-model="end" type="date" :max="today" />
          <UButton
            color="neutral"
            variant="outline"
            icon="i-lucide-chevron-right"
            aria-label="Next week"
            :disabled="!end || end >= today"
            @click="moveWeek(1)"
          />
        </UFieldGroup>
        <UButton
          color="neutral"
          variant="outline"
          icon="i-lucide-refresh-cw"
          aria-label="Refresh sales history"
          :disabled="!end"
          :loading="status === 'pending'"
          @click="refresh()"
        />
      </div>
    </div>

    <p v-if="!end" class="text-muted">Choose an ending date to view sales.</p>
    <p v-else-if="status === 'error'" role="alert">Could not load sales history. Try refreshing.</p>
    <USkeleton v-else-if="!data" class="h-72" aria-label="Loading sales history" />
    <UEmpty
      v-else-if="!data.daily.length"
      icon="i-lucide-chart-column"
      title="No sales recorded this week"
      description="Try another week or change your item selection."
    />
    <BitcraftMarketVolume
      v-else
      :daily="data.daily"
      :end="end"
      :single-item="selectedKeys.length === 1"
      :class="{ 'opacity-50': status === 'pending' }"
    />
  </UCard>

  <UCard
    v-if="end && status !== 'error' && data?.daily.length"
    variant="subtle"
    :ui="{
      header: 'sm:px-5',
      body: '@container p-0 sm:p-0',
      footer: 'flex justify-center p-3 sm:px-4',
    }"
  >
    <template #header>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <h2 class="text-lg font-semibold text-highlighted">Sales history</h2>
        <span class="text-xs tabular-nums text-muted">
          {{ ((page - 1) * data.per_page + 1).toLocaleString() }}–{{
            Math.min(page * data.per_page, total).toLocaleString()
          }}
          of {{ total.toLocaleString() }}
        </span>
      </div>
    </template>
    <UTable
      :data="data.sales"
      :columns="saleColumns"
      :loading="status === 'pending'"
      :ui="{
        th: 'bg-elevated/50 px-3 py-2.5 text-xs whitespace-nowrap text-toned first:pl-5 last:pr-5',
        td: 'py-2.5 px-3 text-toned first:pl-5 last:pr-5',
        tr: 'hover:bg-elevated/60',
      }"
    >
      <template #item_id-cell="{ row }">
        <button
          v-if="options.has(itemKey(row.original))"
          type="button"
          class="flex cursor-pointer whitespace-normal items-center gap-2 text-left font-medium text-highlighted hover:underline"
          :title="`View orders for ${options.get(itemKey(row.original))!.label}`"
          @click="$emit('select', itemKey(row.original))"
        >
          <BitcraftInventoryImg
            :key="itemKey(row.original)"
            :item="options.get(itemKey(row.original))!"
            :width="26"
            :height="26"
            class="size-7 shrink-0"
            aria-hidden="true"
          />
          {{ options.get(itemKey(row.original))!.name }}
        </button>
        <span v-else
          >{{ row.original.item_type === 1 ? "Cargo" : "Item" }} #{{ row.original.item_id }}</span
        >
        <div class="mt-1 text-xs text-muted whitespace-normal @3xl:hidden">
          {{ row.original.listing_type }} · R{{ row.original.region }} ·
          {{ formatTime.format(new Date(row.original.timestamp)) }} UTC
        </div>
      </template>
      <template #listing_type-cell="{ row }">
        <UBadge variant="soft" :color="row.original.listing_type === 'Sell' ? 'warning' : 'info'">{{
          row.original.listing_type
        }}</UBadge>
      </template>
      <template #region-cell="{ row }">R{{ row.original.region }}</template>
      <template #quantity-cell="{ row }">{{ row.original.quantity.toLocaleString() }}</template>
      <template #unit_price-cell="{ row }">{{ row.original.unit_price.toLocaleString() }}</template>
      <template #coins-cell="{ row }">
        <span class="font-medium text-highlighted">{{ row.original.coins.toLocaleString() }}</span>
        <div class="mt-1 text-xs text-muted @3xl:hidden">
          {{ row.original.quantity.toLocaleString() }} ×
          {{ row.original.unit_price.toLocaleString() }}
        </div>
      </template>
      <template #timestamp-cell="{ row }">
        <span class="text-xs text-muted">{{
          formatTime.format(new Date(row.original.timestamp))
        }}</span>
      </template>
    </UTable>
    <template v-if="total > data.per_page" #footer>
      <UPagination
        v-model:page="page"
        size="sm"
        :sibling-count="1"
        :items-per-page="data.per_page"
        :total="total"
      />
    </template>
  </UCard>
</template>
