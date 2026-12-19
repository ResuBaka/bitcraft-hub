<script setup lang="ts">
import type { ItemOption } from "~/types/ItemOption";
import type { MarketOrderStats } from "~/types/MarketOrderStats";
import { rarityToTextClass } from "~/utils";

const props = defineProps<{
  variants: ItemOption[];
  selected: string[];
  counts?: Record<string, MarketOrderStats>;
}>();
const emit = defineEmits<{ change: [keys: string[]] }>();
const compare = ref(props.selected.length > 1);

function choose(key: string) {
  if (!compare.value) {
    if (!props.selected.includes(key)) emit("change", [key]);
  } else if (!props.selected.includes(key)) {
    emit("change", [...props.selected, key]);
  } else if (props.selected.length > 1) {
    emit(
      "change",
      props.selected.filter((selected) => selected !== key),
    );
  }
}

function toggleCompare() {
  compare.value = !compare.value;
  if (!compare.value && props.selected.length > 1) emit("change", props.selected.slice(0, 1));
}
</script>

<template>
  <div
    role="group"
    :aria-label="`Rarity for ${variants[0]?.name}`"
    class="flex flex-wrap items-center gap-1.5"
  >
    <UButton
      v-for="variant in variants"
      :key="variant.key"
      color="neutral"
      size="sm"
      :variant="selected.includes(variant.key) ? 'subtle' : 'outline'"
      :aria-pressed="selected.includes(variant.key)"
      :aria-label="variant.rarity"
      :title="`${variant.rarity} · ${counts?.[variant.key]?.buy ?? 0} buy orders · ${counts?.[variant.key]?.sell ?? 0} sell orders`"
      class="rounded-md aria-pressed:ring-2 aria-pressed:ring-teal-500"
      @click="choose(variant.key)"
    >
      <span class="size-2 rounded-full bg-current" :class="rarityToTextClass(variant.rarity)" />
      {{ variant.rarity }}
      <span v-if="counts" class="text-xs tabular-nums text-muted">
        {{ (counts[variant.key]?.total ?? 0).toLocaleString() }}
      </span>
    </UButton>
    <UCheckbox
      size="sm"
      class="ms-1"
      label="Compare rarities"
      :model-value="compare"
      @update:model-value="toggleCompare"
    />
  </div>
</template>
