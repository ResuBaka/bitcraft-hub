<script setup lang="ts">
import { useResizeObserver } from "@vueuse/core";

const content = useTemplateRef("content");
const height = ref<string>();

// Measure the natural height, keeping the previous space while orders reload.
useResizeObserver(content, ([entry]) => {
  const size = entry?.contentRect.height;
  if (size) height.value = `${size}px`;
});
</script>

<template>
  <div
    class="overflow-clip [overflow-clip-margin:2px] motion-safe:transition-[height] motion-safe:duration-200 motion-safe:ease-out"
    :style="{ height }"
  >
    <div ref="content">
      <slot />
    </div>
  </div>
</template>
