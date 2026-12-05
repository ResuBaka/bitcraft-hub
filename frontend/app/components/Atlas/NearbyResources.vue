<script setup lang="ts">
import { NEARBY_RESOURCE_RADIUS, type NearbyResource } from "~/composables/useAtlasNearbyResources";
import { formatAtlasTravelTime } from "~/utils/atlasMeasurement";
import type { AtlasResourceType } from "~/utils/atlasResources";
import { LARGE_HEX_WIDTH } from "~/utils/worldMap";

defineProps<{
  types: AtlasResourceType[];
  players: { id: string; name: string }[];
  origin?: string;
  results: NearbyResource[];
  status: "idle" | "loading" | "ready" | "partial" | "error";
  routing: boolean;
}>();
const lines = defineModel<"none" | "straight" | "terrain">("lines", { required: true });
const lineTarget = defineModel<string>("lineTarget", { required: true });
const type = defineModel<number>("type");
const emit = defineEmits<{
  center: [];
  player: [id: string];
  clear: [];
  locate: [node: NearbyResource];
}>();
const playerId = ref("");
</script>

<template>
  <section class="nearby-resources" aria-label="Nearby resources">
    <h3>Nearby resources</h3>
    <p v-if="!types.length">Select resource types in Layers to find nearby nodes.</p>
    <template v-else>
      <div class="nearby-controls">
        <button type="button" @click="emit('center')">Find from map center</button>
        <select
          v-if="players.length"
          v-model="playerId"
          aria-label="Find near a tracked player"
          @change="
            emit('player', playerId);
            playerId = '';
          "
        >
          <option value="" disabled>Find near a tracked player…</option>
          <option v-for="player in players" :key="player.id" :value="player.id">
            {{ player.name }}
          </option>
        </select>
      </div>
      <p v-if="!origin">You can also right-click the map to choose a starting point.</p>
      <template v-else>
        <div class="nearby-controls">
          <span>From {{ origin }}</span>
          <button type="button" @click="emit('clear')">Clear</button>
        </div>
        <label v-if="types.length > 1">
          Resource
          <select v-model="type">
            <option :value="undefined">All selected</option>
            <option v-for="resource in types" :key="resource.id" :value="resource.id">
              {{ resource.name }}
            </option>
          </select>
        </label>
        <label>
          Map lines
          <select v-model="lines">
            <option value="none">Off</option>
            <option value="straight">Straight lines</option>
            <option value="terrain">Terrain routes</option>
          </select>
        </label>
        <label v-if="lines !== 'none' && results.length > 1">
          Draw to
          <select v-model="lineTarget">
            <option value="">All results</option>
            <option v-for="(node, index) in results" :key="node.key" :value="node.key">
              {{ index + 1 }}. {{ types.find(({ id }) => id === node.id)?.name ?? node.id }}
            </option>
          </select>
        </label>
        <p v-if="status === 'loading'" role="status">Finding nearby resources…</p>
        <p v-else-if="status === 'idle'" role="status">
          No enabled terrain regions near this point.
        </p>
        <p v-else-if="status === 'error'" role="status">
          Resource data is unavailable near this point.
        </p>
        <p v-else-if="status === 'partial'" role="status">
          Some nearby regions could not be loaded.
        </p>
        <p v-if="!results.length && (status === 'ready' || status === 'partial')">
          No matching nodes found within {{ NEARBY_RESOURCE_RADIUS }} big hexes.
        </p>
        <template v-if="results.length">
          <p>
            Closest by straight-line distance<span v-if="routing">
              · estimating terrain routes…</span
            >
          </p>
          <ol>
            <li v-for="(node, index) in results" :key="node.key">
              <span>
                {{ index + 1 }}. {{ types.find(({ id }) => id === node.id)?.name ?? node.id }} ·
                {{ (node.distance / LARGE_HEX_WIDTH).toFixed(1) }} big hexes ·
                {{ formatAtlasTravelTime(node.seconds) }}
                <small>{{ node.path ? "on foot" : "straight-line estimate" }}</small>
              </span>
              <button
                type="button"
                :aria-label="`Jump to nearby resource ${index + 1}`"
                @click="emit('locate', node)"
              >
                Jump
              </button>
            </li>
          </ol>
          <p
            v-if="
              lines === 'terrain' &&
              results.some((node) => !node.path && (!lineTarget || lineTarget === node.key))
            "
          >
            Dashed lines mark nodes without a terrain route.
          </p>
        </template>
      </template>
    </template>
  </section>
</template>

<style scoped>
.nearby-resources {
  display: grid;
  gap: 0.4rem;
  padding-block: 0.55rem;
  border-block: 1px solid #3c5661;
}
.nearby-resources h3 {
  color: #f0c78c;
  font-weight: 600;
}
.nearby-resources p,
.nearby-resources small {
  color: #a9c0c9;
}
.nearby-controls,
.nearby-resources label,
.nearby-resources li {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.4rem;
}
.nearby-resources li {
  justify-content: space-between;
  padding-block: 0.2rem;
}
.nearby-resources button,
.nearby-resources select {
  max-width: 100%;
  padding: 0.15rem 0.35rem;
  border: 1px solid #47616b;
  border-radius: 0.25rem;
  background: #102531;
}
.nearby-resources button:hover {
  background: #29434f;
}
</style>
