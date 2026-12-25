<script setup lang="ts">
import { searchAtlasLayers, type AtlasLayerOption } from "~/utils/atlasLayerSearch";
import { MAX_RESOURCE_FILTERS } from "~/utils/atlasResources";
import AtlasResourceKey from "./ResourceKey.vue";

const props = defineProps<{
  options: AtlasLayerOption[];
  checked: (row: AtlasLayerOption) => boolean;
  disabled: (row: AtlasLayerOption) => boolean;
  resourceCount: number;
  resourceColor: (id: number) => string;
  icons: ReadonlyMap<number, string>;
  catalogStatus: "idle" | "loading" | "ready" | "error";
}>();
const emit = defineEmits<{
  searching: [active: boolean];
  toggle: [row: AtlasLayerOption, enabled: boolean];
  retry: [];
  close: [];
}>();
const query = ref("");
const input = useTemplateRef<HTMLInputElement>("input");
const results = useTemplateRef<HTMLElement>("results");
const pageSize = 30;
const limit = ref(pageSize);
const matches = computed(() => searchAtlasLayers(props.options, query.value));
const visible = computed(() => matches.value.slice(0, limit.value));
const full = computed(() => props.resourceCount >= MAX_RESOURCE_FILTERS);
watch(query, (value, previous) => {
  if (!!value.trim() !== !!previous.trim()) emit("searching", !!value.trim());
  limit.value = pageSize;
  results.value?.scrollTo(0, 0);
});
onMounted(() => {
  if (matchMedia("(pointer: fine)").matches) input.value?.focus({ preventScroll: true });
});

function clear() {
  query.value = "";
  input.value?.focus({ preventScroll: true });
}
function toggleFirst(event: KeyboardEvent) {
  if (event.isComposing || event.repeat || !query.value.trim()) return;
  const first = visible.value[0];
  if (first && !props.disabled(first)) emit("toggle", first, !props.checked(first));
}
function moveFocus(event: KeyboardEvent, direction: number) {
  const rows = results.value?.querySelectorAll<HTMLInputElement>("input:enabled");
  if (!rows?.length) return;
  const index = [...rows].indexOf(event.target as HTMLInputElement);
  if (index + direction < 0) input.value?.focus();
  else rows[index + direction]?.focus();
}
</script>

<template>
  <div class="layer-search" @keydown.esc.stop.prevent="query ? clear() : emit('close')">
    <div class="search-field">
      <UIcon name="i-lucide-search" aria-hidden="true" />
      <input
        ref="input"
        v-model="query"
        type="search"
        autocomplete="off"
        spellcheck="false"
        aria-label="Search all layers"
        placeholder="Search all layers…"
        @keydown.enter.prevent="toggleFirst"
        @keydown.down.prevent="moveFocus($event, 1)"
      />
      <button v-if="query" type="button" aria-label="Clear layer search" @click="clear">
        <UIcon name="i-lucide-x" aria-hidden="true" />
      </button>
    </div>
    <div
      v-if="query.trim()"
      ref="results"
      class="search-results"
      @keydown.down.prevent="moveFocus($event, 1)"
      @keydown.up.prevent="moveFocus($event, -1)"
    >
      <p v-if="!matches.length && catalogStatus !== 'loading'" role="status">No matching layers.</p>
      <template v-for="(row, index) in visible" :key="`${row.kind}:${row.key}`">
        <h3 v-if="visible[index - 1]?.section !== row.section">
          {{ row.section }}
          <span v-if="row.kind === 'resource'"
            >{{ resourceCount }} / {{ MAX_RESOURCE_FILTERS }}</span
          >
        </h3>
        <p v-if="full && row.kind === 'resource' && visible[index - 1]?.kind !== 'resource'">
          Remove a resource to add another.
        </p>
        <label>
          <input
            type="checkbox"
            :checked="checked(row)"
            :disabled="disabled(row)"
            @change="emit('toggle', row, ($event.target as HTMLInputElement).checked)"
            @keydown.enter.prevent="($event.target as HTMLInputElement).click()"
          />
          <AtlasResourceKey
            v-if="row.kind === 'resource'"
            :color="resourceColor(row.key)"
            :icon-url="icons.get(row.key)"
          />
          <span
            v-else-if="row.badge"
            class="badge"
            :style="{ color: row.color }"
            aria-hidden="true"
            >{{ row.badge }}</span
          >
          {{ row.label }}
          <small v-if="row.kind === 'resource' && (row.tier ?? 0) > 0">T{{ row.tier }}</small>
        </label>
      </template>
      <button v-if="matches.length > limit" type="button" @click="limit += pageSize">
        Show more ({{ matches.length - limit }} remaining)
      </button>
      <p v-if="catalogStatus === 'loading'" role="status">Loading resource types…</p>
      <p v-else-if="catalogStatus === 'error'" role="status">
        Couldn’t load resource types. <button type="button" @click="emit('retry')">Retry</button>
      </p>
    </div>
    <div v-else class="atlas-layer-browser"><slot /></div>
  </div>
</template>

<style scoped>
.layer-search {
  display: flex;
  flex-direction: column;
  gap: 0.6rem;
  min-height: 0;
}
.search-field {
  display: flex;
  align-items: center;
  gap: 0.45rem;
  padding: 0 0.55rem;
  border: 1px solid #47616b;
  border-radius: 0.4rem;
  background: #102531;
  color: #a9c0c9;
}
.search-field:focus-within {
  border-color: #f0c78c;
}
.search-field input {
  flex: 1;
  min-width: 0;
  height: 2.4rem;
  color: #e0edf0;
  font-size: 0.9rem;
  outline: none;
}
.search-field input::-webkit-search-cancel-button {
  display: none;
}
button {
  display: inline-flex;
  align-items: center;
  min-height: 2rem;
  color: #f0c78c;
  cursor: pointer;
}
.search-results,
.atlas-layer-browser {
  overflow: auto;
  overscroll-behavior: contain;
  scrollbar-width: thin;
}
.search-results {
  font-size: 0.85rem;
}
h3 {
  display: flex;
  justify-content: space-between;
  color: #f0c78c;
  font-size: 0.7rem;
  text-transform: uppercase;
  letter-spacing: 0.08em;
}
h3:not(:first-child) {
  margin-top: 0.55rem;
}
p,
small,
h3 span {
  color: #a9c0c9;
  font-size: 0.75rem;
}
label {
  display: flex;
  gap: 0.5rem;
  align-items: center;
  padding: 0.4rem 0.25rem;
  min-height: 2.25rem;
  border-radius: 0.3rem;
  cursor: pointer;
}
label:hover,
label:focus-within {
  background: #274854;
}
label:has(:disabled) {
  opacity: 0.55;
  cursor: default;
}
input[type="checkbox"] {
  appearance: auto;
  flex: 0 0 1rem;
  height: 1rem;
  accent-color: #f0c78c;
}
.badge {
  font-size: 0.7rem;
  font-weight: bold;
}
small {
  margin-left: auto;
}
</style>
