<script setup lang="ts">
import {
  activeBuffsWithTime,
  formatFoodTimer,
  meterValue,
  summarizeFoodBuffs,
} from "~/utils/monitorBars";
import { overviewStatsKey, useOverviewStats } from "~/composables/useOverviewStats";
import { FoodExpiryTracker, vitalAlerts } from "~/utils/accountOverviewAlerts";
import { overviewActivityKey } from "~/composables/useOverviewActivity";

const props = defineProps<{ playerId: string; title?: string }>();
const websocket = useWebsocketStore();
const { data, receivedAt, pending, error, refreshStats } =
  inject(overviewStatsKey, null) ?? useOverviewStats(() => props.playerId);
// Client-only requests can enter "pending" before an async section hydrates.
const mounted = ref(false);
const loading = computed(() => mounted.value && pending.value);
const now = ref(Date.now());
let timer: ReturnType<typeof setInterval> | undefined;
const notify = useOverviewNotify();
const activity = inject(overviewActivityKey, null);
let foodExpiry = new FoodExpiryTracker();
watch(() => activity?.stale.value, (paused) => {
  if (paused) foodExpiry = new FoodExpiryTracker();
});
const lastVitals = new Map<string, boolean>();
watch(
  data,
  (next) => {
    now.value = Date.now();
    if (!notify || !next || activity?.unavailable.value) return;
    for (const event of vitalAlerts(next, activity?.current.value.recipeKind)) {
      if (lastVitals.get(event.type) !== event.active) {
        lastVitals.set(event.type, event.active);
        notify(props.playerId, event);
      }
    }
    for (const event of foodExpiry.snapshot(next, receivedAt.value)) notify(props.playerId, event);
  },
  { immediate: true },
);
onMounted(() => {
  mounted.value = true;
  timer = setInterval(() => {
    if (activity?.stale.value) return;
    now.value = Date.now();
    for (const event of foodExpiry.tick(now.value)) notify?.(props.playerId, event);
  }, 1000);
});
onBeforeUnmount(() => {
  if (timer) clearInterval(timer);
});

const activeBuffs = computed(() =>
  activeBuffsWithTime(
    data.value?.buffs ?? [],
    Math.max(0, Math.floor((now.value - receivedAt.value) / 1000)),
  ),
);
const foodSummary = computed(() => summarizeFoodBuffs(activeBuffs.value));
</script>

<template>
  <section
    class="@container flex min-h-0 min-w-0 flex-col overflow-hidden rounded-lg border border-default p-1.5"
  >
    <div class="flex shrink-0 items-center justify-between gap-1 overflow-x-auto">
      <div class="flex min-w-0 items-center gap-1">
        <slot name="handle" />
        <h3 class="truncate text-base font-semibold">{{ title ?? "Stats" }}</h3>
      </div>
      <div class="flex shrink-0 items-center gap-1">
        <UButton
          icon="i-lucide-refresh-cw"
          color="neutral"
          variant="ghost"
          size="xs"
          :loading="loading"
          aria-label="Refresh stats"
          @click="refreshStats"
        />
        <slot name="actions" />
      </div>
    </div>
    <div class="min-h-0 flex-1 overflow-auto">
      <p v-if="error" class="mt-1 text-sm text-error">Could not load stats. Refresh to retry.</p>
      <p v-if="loading && !data" class="mt-1 text-sm text-muted">Loading…</p>
      <template v-else-if="data">
        <p v-if="!data.available" class="mt-1 text-sm text-muted">
          Stats are not synced for this region.
        </p>
        <div v-else class="grid grid-cols-1 gap-x-2 gap-y-1 @md:grid-cols-2">
          <AccountOverviewStatBar
            label="Health"
            :value="data.health"
            :max="data.max_health"
            color="health"
          />
          <AccountOverviewStatBar
            label="Stamina"
            :value="data.stamina"
            :max="data.max_stamina"
            color="stamina"
          />
          <div class="min-w-0 text-sm @md:col-span-2">
            <div class="flex flex-wrap justify-between gap-x-2">
              <span
                class="font-medium"
                title="Food-associated buffs may also be granted by other sources."
                >Food</span
              >
              <span class="text-muted">
                <template v-if="data.buffs == null || !data.food_metadata_available"
                  >Unavailable</template
                >
                <template v-else-if="!foodSummary.count">{{
                  data.buffs_complete ? "None active" : "Timing unavailable"
                }}</template>
                <BitcraftBuffHint v-else-if="foodSummary.next" :buff="foodSummary.next">
                  <template v-if="foodSummary.next.remaining == null">Permanent</template>
                  <template v-else>
                    {{ formatFoodTimer(foodSummary.next.remaining) }} remaining{{
                      foodSummary.next.paused ? " (paused)" : ""
                    }}{{ foodSummary.count > 1 ? " · next expiry" : "" }}
                  </template>
                </BitcraftBuffHint>
              </span>
            </div>
            <progress
              v-if="
                data.food_metadata_available &&
                foodSummary.next &&
                meterValue(foodSummary.next.remaining, foodSummary.next.duration) !== null
              "
              :value="meterValue(foodSummary.next.remaining, foodSummary.next.duration)!"
              :max="foodSummary.next.duration"
              aria-label="Food buff time remaining"
              class="mt-0.5 block h-1.5 w-full accent-green-500"
            />
            <p v-if="!data.buffs_complete && foodSummary.count" class="mt-1 text-xs text-muted">
              Some buff timing is unavailable.
            </p>
          </div>
          <div
            v-if="activeBuffs.length"
            class="flex flex-wrap items-baseline gap-1 text-xs @md:col-span-2"
          >
            <BitcraftBuffHint
              v-for="buff in activeBuffs"
              :key="`${buff.buff_id}:${buff.start_timestamp}`"
              :buff="buff"
              class="bg-elevated px-1.5 py-0.5"
            />
          </div>
        </div>
        <p v-if="!websocket.isConnected" class="mt-1 text-xs text-muted">
          Snapshot; live updates disconnected
        </p>
      </template>
    </div>
  </section>
</template>
