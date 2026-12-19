<script setup lang="ts">
import { regions } from "~/consts/regions";

const websocket = useWebsocketStore();
const config = useConfigStore();
function list(ids: number[]) {
  if (!config.show_region_as_number) {
    return ids.map((id) => regions[id as keyof typeof regions] ?? `Region ${id}`).join(", ");
  }
  return `${ids.length === 1 ? "Region" : "Regions"} ${ids.join(", ")}`;
}
</script>

<template>
  <div
    v-if="websocket.regionStatus.disconnected.length || websocket.regionStatus.syncing.length"
    role="status"
    class="flex shrink-0 items-center justify-center gap-2 border-b border-warning/40 bg-warning/10 px-4 py-2 text-sm text-highlighted"
  >
    <UIcon name="i-lucide-cloud-off" class="size-4 shrink-0 text-warning" />
    <div>
      <p v-if="websocket.regionStatus.disconnected.length">
        <strong>Disconnected from {{ list(websocket.regionStatus.disconnected) }}.</strong>
        Showing last known data where available. Live alerts are paused for these regions.
      </p>
      <p v-if="websocket.regionStatus.syncing.length">
        <strong>Syncing {{ list(websocket.regionStatus.syncing) }}.</strong>
        Some data may be briefly unavailable.
      </p>
    </div>
  </div>
</template>
