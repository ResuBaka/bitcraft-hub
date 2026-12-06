<script setup lang="ts">
import { boardHeight, boardWidth, hexCenter, HEX_OUTLINE } from "~/utils/claimBrush";
import {
  terrainAt,
  terrainKind,
  type ClaimSurroundings,
  type TERRAIN_COLORS,
} from "~/utils/claimTerrain";

const props = defineProps<{
  data: ClaimSurroundings;
  cols: number;
  rows: number;
  scale: number;
  fills: typeof TERRAIN_COLORS;
  pavingFill: (material: number) => string;
}>();
const canvas = ref<HTMLCanvasElement>();
const cols = computed(() => props.cols + 2 * props.data.margin),
  rows = computed(() => props.rows + 2 * props.data.margin);
const width = computed(() => boardWidth(cols.value)),
  height = computed(() => boardHeight(rows.value));
const hex = new Path2D(HEX_OUTLINE);
// This non-interactive bitmap shares the board's center. Zoom scales the bitmap
// without resampling the atlas or allocating a canvas the size of the zoomed world.
watchEffect(
  () => {
    const el = canvas.value;
    if (!el) return;
    const { margin, terrain, paving } = props.data;
    const resolution = Math.min(1, 4096 / width.value, 4096 / height.value);
    el.width = Math.round(width.value * resolution);
    el.height = Math.round(height.value * resolution);
    const ctx = el.getContext("2d");
    if (!ctx) return;
    const sx = el.width / width.value,
      sy = el.height / height.value;
    const paintSpan = (row: number, start: number, end: number) => {
      for (let col = start; col < end; col++) {
        const i = row * cols.value + col,
          material = paving?.get(i),
          sample = terrainAt(terrain, i);
        if (!material && !sample) continue;
        const fill = material
          ? props.pavingFill(Number(material))
          : props.fills[terrainKind(sample![1])];
        const { x, y } = hexCenter(i, cols.value);
        ctx.setTransform(sx, 0, 0, sy, x * sx, y * sy);
        ctx.fillStyle = ctx.strokeStyle = fill;
        ctx.fill(hex);
        ctx.lineWidth = 1;
        ctx.stroke(hex);
      }
    };
    for (let row = 0; row < rows.value; row++) {
      if (row < margin || row >= rows.value - margin) paintSpan(row, 0, cols.value);
      else {
        paintSpan(row, 0, margin);
        paintSpan(row, cols.value - margin, cols.value);
      }
    }
  },
  { flush: "post" },
);
</script>
<template>
  <canvas
    ref="canvas"
    class="pointer-events-none absolute opacity-80"
    aria-hidden="true"
    :style="{ width: width * scale + 'px', height: height * scale + 'px' }"
  />
</template>
