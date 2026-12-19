<script setup lang="ts">
import { useNow } from "@vueuse/core";
import { formatLeaderboardTime } from "~/utils/leaderboardSkills";

const start = Date.parse("2026-11-13T15:09:56Z");
const now = useNow({ interval: 1000 });
const mounted = ref(false);
onMounted(() => { mounted.value = true; });
</script>

<template>
  <template v-if="mounted">Time (Game is online since {{ formatLeaderboardTime((now.getTime() - start) / 1000) }})</template>
  <template v-else>Time</template>
</template>