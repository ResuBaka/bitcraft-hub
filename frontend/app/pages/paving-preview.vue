<script setup lang="ts">
import { asArray } from "ol/color.js";
import { roadRunRing, roadTileColor } from "~/utils/atlasRoads";
import { PAVING_TEXTURE_COLORS } from "~/utils/pavingColors";
import { MAX_PAVING_PALETTE_BYTES, parsePavingPalette } from "~/utils/pavingPalette";
import {
  OTHER_PAVING_GROUPS,
  PAVING_COLOR_NAMES,
  PAVING_FAMILIES,
} from "~/utils/pavingPreviewCatalog";

useSeoMeta({ title: "Atlas paving preview", robots: "noindex" });

const backgrounds = {
  Neutral: "#676767",
  Grassland: "#62624A",
  "Calm forest": "#414A32",
  "Rocky gardens": "#4C4A56",
} as const;
const background = ref<keyof typeof backgrounds>("Grassland");
const showLabels = ref(true);
const palette = usePavingPalette();
const importInput = useTemplateRef<HTMLInputElement>("importInput");
const paletteMessage = ref("");
const paletteError = ref("");
const pickerReady = ref(false);
onMounted(() => {
  pickerReady.value = true;
});

function swatch(id: number, name: string, tier: number) {
  return { id, name, color: roadTileColor(id, tier), fallback: !PAVING_TEXTURE_COLORS[id] };
}

function pickerColor(color: string) {
  if (color.startsWith("#")) return color;
  // OpenLayers resolves CSS colors through the browser.
  if (!pickerReady.value) return "#000000";
  return `#${asArray(color)
    .slice(0, 3)
    .map((channel) => Math.round(channel).toString(16).padStart(2, "0"))
    .join("")}`.toUpperCase();
}

function changeColor(id: number, color: string, defaultColor: string) {
  if (!/^#[0-9a-f]{6}$/i.test(color)) return;
  const next = { ...palette.value };
  if (color.toUpperCase() === pickerColor(defaultColor)) delete next[id];
  else next[id] = color.toUpperCase();
  palette.value = next;
}

function exportPalette() {
  const url = URL.createObjectURL(
    new Blob([JSON.stringify(palette.value, null, 2) + "\n"], {
      type: "application/json",
    }),
  );
  const download = document.createElement("a");
  download.href = url;
  download.download = "bitcraft-paving-colors.json";
  download.click();
  setTimeout(() => URL.revokeObjectURL(url), 0);
}

async function importPalette(event: Event) {
  const input = event.target as HTMLInputElement;
  const file = input.files?.[0];
  input.value = "";
  if (!file) return;
  paletteMessage.value = "";
  paletteError.value = "";
  try {
    if (file.size > MAX_PAVING_PALETTE_BYTES)
      throw new Error("Palette files must be 64 KiB or smaller.");
    const imported = parsePavingPalette(await file.text());
    const next = { ...palette.value, ...imported };
    if (new Blob([JSON.stringify(next, null, 2) + "\n"]).size > MAX_PAVING_PALETTE_BYTES)
      throw new Error("The combined palette is too large.");
    palette.value = next;
    paletteMessage.value = `Imported ${Object.keys(imported).length} paving colors.`;
  } catch (error) {
    paletteError.value =
      error instanceof SyntaxError
        ? "This file is not valid JSON."
        : error instanceof Error
          ? error.message
          : "Could not read the palette file.";
  }
}

const groups = [
  ...Object.entries(PAVING_FAMILIES).map(([name, ids]) => ({
    name,
    tiles: ids.map((id, index) => swatch(id, `${name} (${PAVING_COLOR_NAMES[index]})`, index + 1)),
  })),
  ...Object.entries(OTHER_PAVING_GROUPS).map(([name, tiles]) => ({
    name,
    tiles: tiles.map(([id, label, tier]) => swatch(id, label, tier)),
  })),
];
const tileCount = groups.reduce((count, { tiles }) => count + tiles.length, 0);

const hexPath = [
  [1, 0],
  [2, 0],
  [0, 1],
  [1, 1],
  [2, 1],
  [1, 2],
  [2, 2],
].map(([x, z]) =>
  "M" + roadRunRing([x!, x!, z!]).map(([px, pz]) => `${px},${pz}`).join(" ") + "Z",
).join("");
</script>

<template>
  <div class="mx-auto max-w-7xl space-y-6 px-4 py-8">
    <header class="space-y-3">
      <NuxtLink to="/map" class="text-primary">← World Atlas</NuxtLink>
      <h1 class="text-3xl font-bold">Atlas paving preview</h1>
      <p>
        Compare all {{ tileCount }} paving types and pick your own colors. Changes are saved in this
        browser and used on the atlas.
      </p>
      <div class="flex flex-wrap items-center gap-4">
        <label>
          Background
          <select v-model="background" class="ms-2 rounded border border-default bg-default p-1">
            <option v-for="(_, name) in backgrounds" :key="name">{{ name }}</option>
          </select>
        </label>
        <label><input v-model="showLabels" type="checkbox" /> Show IDs and colors</label>
      </div>
      <div class="flex flex-wrap items-center gap-3">
        <UButton type="button" color="neutral" variant="outline" @click="importInput?.click()">
          Import palette
        </UButton>
        <input
          ref="importInput"
          type="file"
          accept=".json,application/json"
          hidden
          @change="importPalette"
        />
        <UButton type="button" color="neutral" variant="outline" @click="exportPalette">
          Export palette
        </UButton>
        <p class="text-sm text-muted">
          JSON maps tile IDs to hex colors. Import replaces matching IDs only.
        </p>
      </div>
      <p v-if="paletteMessage" role="status">{{ paletteMessage }}</p>
      <p v-if="paletteError" role="alert" class="text-error">{{ paletteError }}</p>
    </header>
    <section v-for="group in groups" :key="group.name" class="space-y-2">
      <h2 class="text-lg font-semibold">{{ group.name }}</h2>
      <ul class="grid grid-cols-2 gap-2 sm:grid-cols-4 lg:grid-cols-10">
        <li
          v-for="tile in group.tiles"
          :key="tile.id"
          v-memo="[palette[tile.id], background, showLabels, pickerReady]"
          class="min-w-0 overflow-hidden rounded border border-default"
        >
          <svg
            viewBox="-1 -4 20 18"
            class="block h-20 w-full"
            :style="{ backgroundColor: backgrounds[background] }"
            aria-hidden="true"
          >
            <g
              transform="translate(0 10) scale(1 -1)"
              :fill="palette[tile.id] ?? tile.color"
              stroke="#151412"
              stroke-opacity=".42"
              stroke-width=".18"
            >
              <path :d="hexPath" />
            </g>
          </svg>
          <div class="space-y-1 p-2 text-xs">
            <p class="font-medium">{{ tile.name }}</p>
            <p v-if="showLabels" class="break-words font-mono text-muted">
              {{ tile.id }} · {{ palette[tile.id] ?? tile.color }}
            </p>
            <p v-if="tile.fallback && !palette[tile.id]" class="text-muted">Fallback color</p>
            <div class="flex flex-wrap items-center gap-2">
              <input
                type="color"
                class="h-7 w-9 cursor-pointer rounded border border-default"
                :aria-label="`Color for ${tile.name} (${tile.id})`"
                :value="palette[tile.id] ?? pickerColor(tile.color)"
                @change="
                  changeColor(tile.id, ($event.target as HTMLInputElement).value, tile.color)
                "
              />
              <button
                v-if="palette[tile.id]"
                type="button"
                :aria-label="`Reset color for ${tile.name} (${tile.id})`"
                class="text-primary underline"
                @click="changeColor(tile.id, pickerColor(tile.color), tile.color)"
              >
                Reset
              </button>
            </div>
          </div>
        </li>
      </ul>
    </section>
  </div>
</template>
