<script setup lang="ts">
import type { InventoryTradeStats } from "~/types/InventoryTradeStats";

type Quantity = number | bigint;
const props = defineProps<{
  regions: Record<number, Quantity>;
  stands: Record<number, Quantity>;
  trades: Record<number, InventoryTradeStats>;
}>();

const expanded = ref(false);
const format = new Intl.NumberFormat().format;
const zero = () => ({
  total: 0n,
  stand: 0n,
  barter: 0n,
  market: 0n,
  coins: 0n,
  marketDemand: 0n,
  standDemand: 0n as bigint | null,
  barterDemand: 0n as bigint | null,
});
type Counts = ReturnType<typeof zero>;
const demand = (n: Quantity | null | undefined) => (n === null ? null : BigInt(n ?? 0));
const sumDemand = (a: bigint | null, b: bigint | null) => (a === null || b === null ? null : a + b);

const regions = computed(() =>
  Object.entries(props.regions)
    .map(([id, total]) => {
      const region = Number(id);
      const t = props.trades[region];
      return {
        region,
        counts: {
          total: BigInt(total),
          stand: BigInt(props.stands[region] ?? 0),
          barter: BigInt(t?.barter_stock ?? 0),
          market: BigInt(t?.market_sell ?? 0),
          coins: BigInt(t?.market_coins ?? 0),
          marketDemand: BigInt(t?.market_requested ?? 0),
          standDemand: demand(t?.stand_requested),
          barterDemand: demand(t?.barter_requested),
        },
      };
    })
    .sort((a, b) =>
      a.counts.total > b.counts.total
        ? -1
        : a.counts.total < b.counts.total
          ? 1
          : a.region - b.region,
    ),
);

const globalCounts = computed(() =>
  regions.value.reduce(
    (sum, { counts: c }) => ({
      total: sum.total + c.total,
      stand: sum.stand + c.stand,
      barter: sum.barter + c.barter,
      market: sum.market + c.market,
      coins: sum.coins + c.coins,
      marketDemand: sum.marketDemand + c.marketDemand,
      standDemand: sumDemand(sum.standDemand, c.standDemand),
      barterDemand: sumDemand(sum.barterDemand, c.barterDemand),
    }),
    zero(),
  ),
);

function tableRows(c: Counts) {
  const requested = (n: bigint | null) => (n === null ? "Unlimited" : format(n));
  const rows = [
    {
      label: "Normal inventory",
      stock: c.total - c.stand - c.barter - c.market - c.coins,
      requested: "—",
    },
    { label: "Trader Stand", stock: c.stand, requested: requested(c.standDemand) },
    { label: "Barter Stall / Counter", stock: c.barter, requested: requested(c.barterDemand) },
    { label: "Town Market", stock: c.market, requested: format(c.marketDemand) },
  ];
  if (c.coins) rows.push({ label: "Town Market buy-order funds", stock: c.coins, requested: "—" });
  return rows;
}

const sections = computed(() => [
  { region: null, counts: globalCounts.value },
  ...(expanded.value ? regions.value : []),
]);
</script>

<template>
  <div class="mt-2 text-xs text-gray-600 dark:text-gray-300">
    <table class="w-full text-right tabular-nums">
      <thead>
        <tr>
          <th class="text-left">Location</th>
          <th>Stock</th>
          <th>Requested</th>
        </tr>
      </thead>
      <tbody v-for="section in sections" :key="section.region ?? 'all'">
        <tr v-if="section.region !== null" class="border-t">
          <th scope="rowgroup" class="pt-2 text-left">
            Region <BitcraftRegion :region="section.region" />
          </th>
          <td class="pt-2 font-semibold">{{ format(section.counts.total) }}</td>
          <td />
        </tr>
        <tr v-for="row in tableRows(section.counts)" :key="row.label">
          <th scope="row" class="text-left font-normal">{{ row.label }}</th>
          <td>{{ format(row.stock) }}</td>
          <td>{{ row.requested }}</td>
        </tr>
      </tbody>
    </table>
    <button
      type="button"
      class="mt-1 cursor-pointer underline"
      :aria-expanded="expanded"
      @click="expanded = !expanded"
    >
      {{ expanded ? "Hide regions" : "By region" }}
    </button>
  </div>
</template>
