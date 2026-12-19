<script setup lang="ts">
import type { RoadTileDetails } from "~/utils/atlasRoads";

// Pointer changes should update just this readout, not the whole map page.
defineProps<{ pointer: { coordinates: string; paving?: RoadTileDetails }; showRoads: boolean }>();
</script>

<template>
  <span v-if="pointer.coordinates">{{ pointer.coordinates }}</span>
  <span v-if="showRoads && pointer.paving" class="atlas-hovered-paving">
    {{ pointer.paving.name
    }}<template v-if="pointer.paving.tier"> · Tier {{ pointer.paving.tier }}</template>
  </span>
</template>

<style scoped>
.atlas-hovered-paving {
  flex-basis: 100%;
}
</style>
