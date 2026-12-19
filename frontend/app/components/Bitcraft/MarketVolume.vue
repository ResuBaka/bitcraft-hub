<script setup lang="ts">
import type { TableColumn } from "@nuxt/ui";
import type { MarketSalesDay } from "~/types/MarketSalesDay";

const props = defineProps<{ daily: MarketSalesDay[]; end: string; singleItem: boolean }>();

const metrics = {
  units: { label: "Units sold", icon: "i-lucide-package", color: "var(--color-teal-500)" },
  coins: { label: "Coins exchanged", icon: "i-lucide-coins", color: "var(--color-amber-500)" },
  trades: { label: "Sales", icon: "i-lucide-arrow-left-right", color: "var(--color-sky-500)" },
  average_unit_price: {
    label: "Avg. coins / unit",
    icon: "i-lucide-chart-no-axes-combined",
    color: "var(--color-violet-500)",
  },
};
type Metric = keyof typeof metrics;
const metric = ref<Metric>("units");
const showTable = ref(false);
const keys = computed(() =>
  (Object.keys(metrics) as Metric[]).filter(
    (key) => props.singleItem || key !== "average_unit_price",
  ),
);
watch(keys, () => {
  if (!keys.value.includes(metric.value)) metric.value = "units";
});

const totals = computed(() => {
  let units = 0n,
    coins = 0n,
    trades = 0n;
  for (const day of props.daily) {
    units += BigInt(day.units);
    coins += BigInt(day.coins);
    trades += BigInt(day.trades);
  }
  return { units, coins, trades, average_unit_price: units ? Number(coins) / Number(units) : null };
});

const format = (value: string | bigint | number | null) => {
  if (value == null) return "—";
  if (typeof value === "number")
    return value.toLocaleString(undefined, { maximumFractionDigits: 2 });
  return BigInt(value).toLocaleString();
};
const compact = new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 });
const shortDate = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  timeZone: "UTC",
});

// The API only returns days with sales. Keep all seven UTC dates on the axis.
const days = computed(() => {
  const end = new Date(props.end);
  return Array.from({ length: 7 }, (_, index) => {
    const date = new Date(end);
    date.setUTCDate(end.getUTCDate() - 6 + index);
    const day = date.toISOString().slice(0, 10);
    const record = props.daily.find((row) => row.day === day);
    const value = record?.[metric.value] ?? (metric.value === "average_unit_price" ? null : 0);
    return { label: shortDate.format(date), record, value: value == null ? null : Number(value) };
  });
});

const tooltipRows = (label?: string) => {
  const record = days.value.find((day) => day.label === label)?.record;
  return record
    ? keys.value.map((key) => ({ label: metrics[key].label, value: format(record[key]) }))
    : [];
};

const columns = computed<TableColumn<MarketSalesDay>[]>(() => [
  { accessorKey: "day", header: "Date (UTC)" },
  ...keys.value.map((key) => ({ accessorKey: key, header: metrics[key].label })),
]);
</script>

<template>
  <div class="space-y-4">
    <div
      class="grid gap-2 sm:gap-3"
      :class="singleItem ? 'grid-cols-2 xl:grid-cols-4' : 'grid-cols-3'"
    >
      <button
        v-for="key in keys"
        :key="key"
        type="button"
        class="flex min-w-0 cursor-pointer flex-col justify-between gap-1.5 rounded-lg border p-2 text-left transition-colors sm:p-3"
        :class="
          !showTable && metric === key
            ? 'border-(--accent) bg-(--accent)/10'
            : 'border-default hover:bg-elevated'
        "
        :style="{ '--accent': metrics[key].color }"
        :aria-pressed="!showTable && metric === key"
        :title="`${metrics[key].label}: ${format(totals[key])}`"
        @click="
          metric = key;
          showTable = false;
        "
      >
        <span class="flex items-center gap-2 text-xs font-medium text-toned sm:text-sm">
          <UIcon
            :name="metrics[key].icon"
            class="hidden size-4 shrink-0 text-(--accent) sm:block"
          />
          {{ metrics[key].label }}
        </span>
        <span
          class="max-w-full break-all text-base font-semibold tracking-tight text-highlighted tabular-nums sm:text-xl xl:text-2xl"
        >
          <span class="sm:hidden">{{
            key === "average_unit_price" ? format(totals[key]) : compact.format(totals[key]!)
          }}</span>
          <span class="hidden sm:inline">{{ format(totals[key]) }}</span>
        </span>
      </button>
    </div>

    <div class="flex items-center justify-between gap-2">
      <div class="text-sm font-medium text-toned">
        {{ showTable ? "Daily breakdown" : `${metrics[metric].label} by day` }}
      </div>
      <UFieldGroup>
        <UButton
          v-for="view in [false, true]"
          :key="String(view)"
          :icon="view ? 'i-lucide-table-2' : 'i-lucide-chart-column'"
          :aria-label="view ? 'Show daily table' : 'Show daily chart'"
          :aria-pressed="showTable === view"
          color="neutral"
          size="sm"
          :variant="showTable === view ? 'solid' : 'outline'"
          @click="showTable = view"
        />
      </UFieldGroup>
    </div>
    <LazyUTable
      v-if="showTable"
      :data="daily"
      :columns="columns"
      :ui="{
        td: 'py-2 tabular-nums text-right first:text-left',
        th: 'whitespace-nowrap text-right first:text-left',
      }"
    >
      <template v-for="key in keys" :key="key" #[`${key}-cell`]="{ row }">
        {{ format(row.original[key]) }}
      </template>
    </LazyUTable>
    <UChart
      v-else
      type="bar"
      :data="days"
      index="label"
      :categories="[{ key: 'value', label: metrics[metric].label, color: metrics[metric].color }]"
      :height="218"
      :format="compact.format"
      :aria-label="`${metrics[metric].label} by day, week ending ${end} UTC`"
      :tooltip="{ content: { ariaLabel: '' } }"
    >
      <template #tooltip="{ title }">
        <p class="font-medium">{{ title }} · UTC</p>
        <div v-for="row in tooltipRows(title)" :key="row.label" class="flex justify-between gap-4">
          <span class="text-muted">{{ row.label }}</span>
          <span class="font-medium tabular-nums">{{ row.value }}</span>
        </div>
        <p v-if="!days.some((day) => day.label === title && day.record)">No recorded sales</p>
      </template>
    </UChart>
    <p v-if="singleItem || (!showTable && daily.length < 7)" class="text-xs text-muted">
      <template v-if="!showTable && daily.length < 7">Blank days have no recorded sales. </template>
      <template v-if="singleItem">Average price is weighted by units sold.</template>
    </p>
  </div>
</template>
