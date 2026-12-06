<script setup lang="ts">
import { useStorage } from "@vueuse/core";
import { searchPlacements, type PlacementOption } from "~/utils/claimPlacementPicker";

const props = defineProps<{
  kind: "paving" | "building";
  label: string;
  items: PlacementOption[];
  loading?: boolean;
}>();
const placeholder = computed(() =>
  props.kind === "building" ? "Choose a building" : "Choose paving",
);
const model = defineModel<string>();
const emit = defineEmits<{ pick: [value: string] }>();
const query = ref("");
const recent = useStorage<string[]>(() => `claim-planner:recent-${props.kind}`, [], undefined, {
  writeDefaults: false,
});
const options = computed(() => searchPlacements(props.items, query.value));
const selected = computed(() => props.items.find((item) => item.value === model.value));
const shortcuts = computed(() =>
  recent.value
    .flatMap((value) => {
      const item = props.items.find((i) => i.value === value);
      return item && value !== model.value ? [item] : [];
    })
    .slice(0, 4),
);

function choose(value: string) {
  const previous = selected.value?.value;
  recent.value = [...new Set([value, ...(previous ? [previous] : []), ...recent.value])].slice(
    0,
    5,
  );
  model.value = value;
  emit("pick", value);
}
</script>

<template>
  <div class="space-y-2">
    <UFormField :label="label">
      <USelectMenu
        :model-value="model"
        @update:model-value="choose"
        v-model:search-term="query"
        :items="options"
        value-key="value"
        ignore-filter
        virtualize
        :loading="loading"
        class="w-full"
        :placeholder="placeholder"
        :search-input="{
          placeholder: 'Search name, tier or #ID…',
          'aria-label': `Search ${label.toLowerCase()}`,
        }"
        :content="{ align: 'start' }"
        :ui="{ content: 'w-[min(22rem,calc(100vw-1rem))]', itemLabel: 'whitespace-normal' }"
      >
        <template #leading>
          <span
            v-if="selected?.color"
            aria-hidden="true"
            class="size-4 rounded-sm ring-1 ring-black/20"
            :style="{ backgroundColor: selected.color }"
          />
          <UIcon
            v-else
            :name="kind === 'building' ? 'i-lucide-house' : 'i-lucide-layers'"
            class="size-4"
          />
        </template>
        <template #default
          ><span class="truncate">{{ selected?.label ?? placeholder }}</span></template
        >
        <template #item-leading="{ item }">
          <span
            v-if="item.color"
            aria-hidden="true"
            class="size-6 shrink-0 rounded-md ring-1 ring-inset ring-black/20"
            :style="{ backgroundColor: item.color }"
          />
          <BitcraftInventoryImg
            v-else-if="item.asset"
            :key="item.value"
            aria-hidden="true"
            class="size-7 shrink-0"
            :item="{ name: item.label, icon_asset_name: item.asset }"
            :height="28"
            :width="28"
          />
          <UIcon
            v-else
            :name="item.value === 'custom' ? 'i-lucide-map-pin' : 'i-lucide-house'"
            class="mx-1 size-5 shrink-0 text-muted"
          />
        </template>
        <template #item-description="{ item }">
          {{
            item.value === "custom"
              ? "Name your own marker"
              : [item.tier && item.tier > 0 ? `Tier ${item.tier}` : null, `#${item.value}`]
                  .filter(Boolean)
                  .join(" · ")
          }}
        </template>
        <template #empty>{{
          loading ? "Loading catalog…" : "No matches. Try another name or ID."
        }}</template>
      </USelectMenu>
    </UFormField>
    <div v-if="shortcuts.length" class="space-y-1">
      <span class="text-xs font-medium text-muted">Recent picks</span>
      <div class="flex flex-wrap gap-1">
        <UButton
          v-for="item in shortcuts"
          :key="item.value"
          size="xs"
          color="neutral"
          variant="subtle"
          class="max-w-full"
          :title="item.value === 'custom' ? item.label : `${item.label} · #${item.value}`"
          :aria-label="`Use ${item.label}`"
          @click="choose(item.value)"
        >
          <span
            v-if="item.color"
            aria-hidden="true"
            class="size-3 shrink-0 rounded-sm ring-1 ring-black/20"
            :style="{ backgroundColor: item.color }"
          />
          <span class="truncate">{{ item.label }}</span>
        </UButton>
      </div>
    </div>
  </div>
</template>
