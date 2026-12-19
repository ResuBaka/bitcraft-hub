<script setup lang="ts">
import type { ItemDesc } from "~/types/ItemDesc";
import { rarityToTextClass, tierToTextClass } from "~/utils";

withDefaults(
  defineProps<{
    item?: Pick<ItemDesc, "name" | "tier" | "rarity" | "icon_asset_name">;
    fallback: string;
    size?: number;
  }>(),
  { size: 24 },
);
</script>

<template>
  <span v-if="item" class="inline-flex items-center gap-2 align-middle">
    <BitcraftInventoryImg
      :key="item.icon_asset_name"
      :item="item"
      :width="size"
      :height="size"
      class="shrink-0"
      aria-hidden="true"
    />
    <span>
      <span :class="tierToTextClass(item.tier)">T{{ item.tier }} · {{ item.name }}</span>
      <span :class="rarityToTextClass(item.rarity)"> ({{ item.rarity }})</span>
    </span>
  </span>
  <span v-else>{{ fallback }}</span>
</template>
