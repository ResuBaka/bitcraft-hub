<script setup lang="ts">
import type { LeaderboardTool } from "~/types/LeaderboardTool";
import { formatLeaderboardTime } from "~/utils/leaderboardSkills";

type Row = {
  player_id: string | number | bigint;
  player_name: string | null;
  signed_in?: boolean;
  experience?: number | bigint;
  level?: number;
  time_played?: number | bigint;
  tool?: LeaderboardTool;
};

const props = defineProps<{
  skill: string;
  rows: Row[];
  loading: boolean;
  comparisons?: Map<string, { rank: number; title: string }>;
}>();
const format = new Intl.NumberFormat().format;
const time = computed(() => props.skill === "Time Played" || props.skill === "Time Online");
const hourly = computed(() => props.skill === "Experience Per Hour");
const profession = computed(() =>
  !time.value && !hourly.value && !["Experience", "Level", "Skills", "Professions"].includes(props.skill),
);
const entries = computed(() => props.rows.map((row, index) => {
  const snapshot = props.comparisons?.get(String(row.player_id));
  const change = snapshot ? snapshot.rank - index - 1 : 0;
  return { row, title: snapshot?.title, change };
}));
const average = computed(() => {
  const total = props.rows.reduce((sum, row) => sum + Number(row.experience ?? 0), 0);
  return Math.ceil(total / (props.rows.length || 1));
});
</script>

<template>
  <table class="min-w-full text-sm" :aria-busy="loading">
    <thead class="border-b border-accented text-highlighted">
      <tr>
        <th scope="col" class="w-20 px-4 py-3 text-center font-semibold">Rank</th>
        <th scope="col" class="px-4 py-3 text-center font-semibold">Player</th>
        <th v-if="profession" scope="col" class="px-4 py-3 text-start font-semibold">Equipped tool</th>
        <th v-if="profession" scope="col" class="px-4 py-3 text-center font-semibold">Level</th>
        <th scope="col" class="px-4 py-3 text-right font-semibold" :class="time ? 'w-100' : !profession && 'w-48'">
          <BitcraftLeaderboardTimeHeader v-if="time" />
          <template v-else-if="hourly">Experience/h {{ format(average) }}</template>
          <template v-else>{{ skill === "Level" ? "Level" : "Experience" }}</template>
        </th>
      </tr>
    </thead>
    <tbody class="divide-y divide-default whitespace-nowrap text-muted">
      <tr v-if="!rows.length">
        <td :colspan="profession ? 5 : 3" class="py-6 text-center">
          <UProgress v-if="loading" color="neutral" aria-label="Loading leaderboard" />
          <template v-else>No data</template>
        </td>
      </tr>
      <tr v-for="({ row, title, change }, index) in entries" :key="String(row.player_id)" class="hover:bg-neutral-200 dark:hover:bg-neutral-700">
        <td class="px-4 py-3 text-center">
          <span class="font-medium text-gray-900 dark:text-gray-100">{{ index + 1 }}</span>
          <span
            v-if="title"
            class="ml-1.5 text-xs font-medium"
            :class="change > 0 ? 'text-green-600 dark:text-green-400' : change < 0 ? 'text-red-600 dark:text-red-400' : 'text-gray-500'"
            :title="title"
          >{{ change ? (change > 0 ? '▲ ' : '▼ ') + format(Math.abs(change)) : '—' }}</span>
        </td>
        <td class="px-4 py-3 text-center">
          <NuxtLink
            :to="`/players/${row.player_id}`"
            class="font-semibold hover:underline"
            :class="row.signed_in ? 'text-emerald-600 dark:text-emerald-400' : 'text-gray-900 dark:text-gray-100'"
          >
            <BitcraftPlayerName :player-id="row.player_id">{{ row.player_name }}</BitcraftPlayerName>
          </NuxtLink>
        </td>
        <td v-if="profession" class="px-4 py-3"><BitcraftLeaderboardTool :tool="row.tool" /></td>
        <td v-if="profession" class="px-4 py-3 text-center">{{ format(row.level ?? 0) }}</td>
        <td class="px-4 py-3 text-right">
          <template v-if="time">{{ formatLeaderboardTime(Number(row.time_played ?? 0)) }}</template>
          <template v-else-if="hourly">{{ format(row.experience ?? 0) }}</template>
          <template v-else-if="skill === 'Level'">{{ format(row.level ?? 0) }}</template>
          <BitcraftAnimatedNumber v-else :value="Number(row.experience ?? 0)" :speed="8" :formater="format" color />
        </td>
      </tr>
    </tbody>
  </table>
</template>