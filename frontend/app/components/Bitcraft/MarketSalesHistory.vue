<script setup lang="ts">
import type { ItemOption } from "~/types/ItemOption";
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
const format = new Intl.NumberFormat().format;
const formatTime = new Intl.DateTimeFormat(undefined, {
  timeZone: "UTC",
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hourCycle: "h23",
});
const sales = computed(() => (data.value?.sales ?? []).map((sale) => {
  const key = `${sale.item_type}:${sale.item_id}`;
  return { sale, key, time: formatTime.format(new Date(sale.timestamp)), option: props.options.get(key) };
}));
</script>

<template>
  <UCard variant="subtle" :ui="{ body: 'space-y-4 sm:p-5' }">
    <div class="flex flex-wrap items-center justify-between gap-3">
      <div>
        <h2 class="text-lg font-semibold text-highlighted">Trading volume</h2>
        <p class="text-sm text-muted">
          {{
            selectedKeys.length === 1
              ? options.get(selectedKeys[0]!)?.label || "Selected item"
              : selectedKeys.length
                ? `${selectedKeys.length} selections`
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
    <div class="relative overflow-x-auto">
      <UProgress
        v-if="status === 'pending'"
        class="absolute inset-x-0 top-0"
        aria-label="Loading sales history"
      />
      <table class="w-full text-left text-sm whitespace-nowrap text-toned" :aria-busy="status === 'pending'">
        <thead class="border-b border-accented bg-elevated/50 text-xs">
          <tr class="[&>th]:px-3 [&>th]:py-2.5 [&>th]:font-semibold">
            <th scope="col" class="first:pl-5">Item</th>
            <th scope="col" class="hidden @3xl:table-cell">Filled</th>
            <th scope="col" class="hidden @3xl:table-cell">Region</th>
            <th scope="col" class="hidden text-right @3xl:table-cell">Units</th>
            <th scope="col" class="hidden text-right @3xl:table-cell">Coins / unit</th>
            <th scope="col" class="text-right">Total coins</th>
            <th scope="col" class="hidden text-right last:pr-5 @3xl:table-cell">Time (UTC)</th>
          </tr>
        </thead>
        <tbody class="divide-y divide-default tabular-nums">
          <tr v-if="!sales.length"><td colspan="7" class="py-6 text-center">No data</td></tr>
          <tr
            v-for="({ sale, key, time, option }, index) in sales"
            :key="index"
            class="hover:bg-elevated/60 [&>td]:px-3 [&>td]:py-2.5"
          >
            <td class="first:pl-5">
              <button
                v-if="option"
                type="button"
                class="flex cursor-pointer items-center gap-2 text-left font-medium whitespace-normal text-highlighted hover:underline"
                :title="`View orders for ${option.label}`"
                @click="$emit('select', key)"
              >
                <BitcraftInventoryImg :key="key" :item="option" :width="26" :height="26" class="size-7 shrink-0" aria-hidden="true" />
                <span>
                  {{ option.name }}
                  <span class="block text-xs text-muted">{{ option.rarity }}</span>
                </span>
              </button>
              <span v-else>{{ sale.item_type === 1 ? "Cargo" : "Item" }} #{{ sale.item_id }}</span>
              <div class="mt-1 text-xs whitespace-normal text-muted @3xl:hidden">
                {{ sale.listing_type }} · R{{ sale.region }} · {{ time }} UTC
              </div>
            </td>
            <td class="hidden @3xl:table-cell">
              <UBadge variant="soft" :color="sale.listing_type === 'Sell' ? 'warning' : 'info'">
                {{ sale.listing_type }}
              </UBadge>
            </td>
            <td class="hidden @3xl:table-cell">R{{ sale.region }}</td>
            <td class="hidden text-right @3xl:table-cell">{{ format(sale.quantity) }}</td>
            <td class="hidden text-right @3xl:table-cell">{{ format(sale.unit_price) }}</td>
            <td class="text-right">
              <span class="font-medium text-highlighted">{{ format(sale.coins) }}</span>
              <div class="mt-1 text-xs text-muted @3xl:hidden">
                {{ format(sale.quantity) }} × {{ format(sale.unit_price) }}
              </div>
            </td>
            <td class="hidden text-right text-xs text-muted last:pr-5 @3xl:table-cell">{{ time }}</td>
          </tr>
        </tbody>
      </table>
    </div>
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
