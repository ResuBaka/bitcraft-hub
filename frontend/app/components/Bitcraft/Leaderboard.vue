<script setup lang="ts">
import { compareSkillNames } from "~/utils/skillOrder";
import { leaderboardIcons as icons } from "~/utils/leaderboardSkills";
import type { LeaderboardBoard } from "~/types/LeaderboardBoard";
import type { LeaderboardBoardSnapshot } from "~/types/LeaderboardBoardSnapshot";
import type { LeaderboardBoardUpdate } from "~/types/LeaderboardBoardUpdate";
import { acceptsLeaderboardSnapshot, applyLeaderboardDelta } from "~/utils/leaderboardLive";
import { watch } from "vue";

const numberFormat = new Intl.NumberFormat(undefined);

const { data: boards } = await useFetchMsPack<LeaderboardBoard[]>("/leaderboard/boards");

const route = useRoute();
const router = useRouter();

const summaryBoards = new Set(["Experience", "Level", "Experience Per Hour", "Skills", "Professions"]);
const skills = computed(() =>
  (boards.value ?? []).map((board) => board.name).filter((name) => !summaryBoards.has(name)).sort(compareSkillNames),
);

const selectedSkills = ref(typeof route.query.skill === "string" ? route.query.skill : "Professions");
const selectedBoardId = computed(() => boards.value?.find((board) => board.name === selectedSkills.value)?.id ?? -1);
const boardTopic = computed(() => `leaderboard_delta.${selectedBoardId.value}`);
const { data: snapshot, pending } = await useLazyFetchMsPack<LeaderboardBoardSnapshot>(
  () => `/leaderboard/boards/${selectedBoardId.value}`,
);
const liveBoard = shallowRef<LeaderboardBoardUpdate>();
const rows = computed(() => {
  const id = selectedBoardId.value;
  if (liveBoard.value?.board_id === id) return liveBoard.value.rows;
  return snapshot.value?.board_id === id ? snapshot.value.rows : [];
});

type LeaderboardSnapshots = {
  board: string;
  entries: { player_id: number | bigint; rank: number | bigint; captured_at: string }[];
};
const snapshotPlayerIds = computed(() =>
  rows.value.map((entry) => entry.player_id).sort().join(","),
);
const { data: snapshots, refresh: refreshSnapshots } = useLazyFetchMsPack<LeaderboardSnapshots>(
  () => `/leaderboard/rank-snapshots?board=${encodeURIComponent(selectedSkills.value)}&players=${snapshotPlayerIds.value}`,
  { server: false, enabled: () => !!snapshotPlayerIds.value },
);
const snapshotTime = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium", timeStyle: "short", timeZone: "UTC",
});
const snapshotsByPlayer = computed(() => {
  if (snapshots.value?.board !== selectedSkills.value) return;
  return new Map(snapshots.value.entries.map((entry) => {
    const date = new Date(entry.captured_at);
    const time = Number.isNaN(date.getTime()) ? "unknown time" : `${snapshotTime.format(date)} UTC`;
    return [String(entry.player_id), {
      rank: Number(entry.rank),
      title: `Previously #${numberFormat.format(entry.rank)} · Snapshot ${time}`,
    }];
  }));
});
watch(selectedSkills, (newValue) => {
  const currentQuery = route.query;
  router.push({ query: { ...currentQuery, skill: newValue } });
});


const websocket = useWebsocketStore();
let needsSync = true;
let lastGapSyncAt = 0;

function requestBoardSync() {
  const boardId = selectedBoardId.value;
  const current = liveBoard.value?.board_id === boardId ? liveBoard.value : undefined;
  websocket.sendMessage({
    t: "SyncLeaderboardBoard",
    c: { board_id: boardId, epoch: current?.epoch ?? null, revision: current?.revision ?? null },
  });
}

// The delta handler owns the topic. Reset frames use the same subscription.
registerWebsocketMessageHandler("LeaderboardBoardReset", [], (message) => {
  if (!acceptsLeaderboardSnapshot(selectedBoardId.value, liveBoard.value, message)) return;
  liveBoard.value = message;
  lastGapSyncAt = 0;
});
registerWebsocketMessageHandler("LeaderboardBoardDelta", boardTopic, (message) => {
  const result = applyLeaderboardDelta(selectedBoardId.value, liveBoard.value, message);
  if (result.status === "applied") {
    liveBoard.value = result.board;
    lastGapSyncAt = 0;
  } else if (result.status === "resync" && Date.now() - lastGapSyncAt >= 500) {
    lastGapSyncAt = Date.now();
    requestBoardSync();
  }
});

registerWebsocketMessageHandler("SubscribedTopics", [], (topics) => {
  if (!needsSync || !topics.includes(boardTopic.value)) return;
  needsSync = false;
  requestBoardSync();
});
watch(() => websocket.isConnected, (connected) => {
  if (!connected) {
    // Keep the last revision for a cheap resume on reconnect.
    needsSync = true;
    lastGapSyncAt = 0;
  }
});
function requestSubscriptionStatus() {
  if (websocket.isConnected) websocket.sendMessage({ t: "ListSubscribedTopics" });
}
watch(boardTopic, () => {
  liveBoard.value = undefined;
  needsSync = true;
  lastGapSyncAt = 0;
  requestSubscriptionStatus();
});
onMounted(requestSubscriptionStatus);

// Rank comparison snapshots change once per UTC day, not every 30 seconds.
let snapshotTimer: ReturnType<typeof setTimeout> | undefined;
function scheduleSnapshotRefresh() {
  const now = new Date();
  const nextMidnight = Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate() + 1);
  snapshotTimer = setTimeout(() => {
    void refreshSnapshots({ dedupe: "defer" });
    scheduleSnapshotRefresh();
  }, nextMidnight - now.getTime() + 60_000);
}
onMounted(scheduleSnapshotRefresh);
onUnmounted(() => { if (snapshotTimer) clearTimeout(snapshotTimer); });

const skillMenu = computed(() => {
  const menu = [
    { value: "Professions", label: "Professions experience" },
    { value: "Skills", label: "Skills experience" },
    { value: "Experience", label: "Total experience" },
    { value: "Level", label: "Total level" },
    // { value: "Experience Per Hour", label: "Experience Per Hour" },
  ];

  for (const skill of skills.value) {
    menu.push({ value: skill, label: skill });
  }

  return menu.map((item) => ({
    ...item,
    icon: icons[item.value]?.icon,
  }));
});

</script>

<template>
  <UContainer class="py-6">
    <div class="flex flex-col gap-6">
      <div class="flex flex-col gap-4">
        <div class="flex flex-col lg:flex-row gap-4">
          <div class="flex flex-col gap-2 lg:w-70 shrink-0">
            <div class="flex flex-col gap-3">
              <div class="flex flex-col items-center gap-3 text-center">
                <h1 class="text-2xl font-semibold tracking-tight">Leaderboards</h1>
              </div>
            </div>
            <UButton
              v-for="skill in skillMenu"
              :key="skill.value"
              :variant="selectedSkills === skill.value ? 'solid' : 'soft'"
              color="neutral"
              size="md"
              block
              @click="selectedSkills = skill.value"
            >
              <template #leading>
                <UIcon
                  v-if="skill.icon"
                  :name="skill.icon"
                  :class="icons[skill.value]?.class || 'text-gray-500'"
                />
              </template>
              {{ skill.label }}
            </UButton>
          </div>

          <div class="min-w-0 rounded-lg border border-gray-200 shadow-sm dark:border-gray-800 flex-1">
            <div class="w-full overflow-x-auto">
              <BitcraftLeaderboardTable
                :key="selectedSkills"
                :skill="selectedSkills"
                :rows="rows"
                :loading="pending && !rows.length"
                :comparisons="snapshotsByPlayer"
              />
            </div>
          </div>
        </div>
      </div>
    </div>
  </UContainer>
</template>
