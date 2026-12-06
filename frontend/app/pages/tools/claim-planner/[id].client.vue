<script setup lang="ts">
import { useMediaQuery } from "@vueuse/core";
import { maxBoardZoom, minBoardZoom } from "~/utils/claimBrush";
import {
  hexKey,
  buildingCells,
  shortcutTargets,
  canToggleChange,
  type PlanAppearance,
  projectPlan,
  visiblePlanCells,
  type PlanChange,
  type PlanField,
} from "~/utils/claimPlanner";
import { PAVING_TEXTURE_COLORS } from "~/utils/pavingColors";
import { PAVING_TILE_DETAILS } from "~/utils/pavingPreviewCatalog";

import { compareClaim, projectLiveClaim } from "~/utils/claimLayers";

definePageMeta({ layout: "map", key: (route) => route.path });
const id = String(useRoute().params.id);
const {
  name,
  cols,
  rows,
  grid,
  live,
  parts,
  sync,
  changes,
  editor,
  author,
  ready,
  role,
  canEdit,
  authHeaders,
  editCode,
  needsEditCode,
  enterEditCode,
  checkingCode,
  codeError,
  needsPassword,
  unlock,
  unlocking,
  unlockError,
  saving,
  syncError,
  editError,
  submit,
} = useClaimPlan(id);
useSeoMeta({
  title: () => (name.value ? `${name.value} · Claim Planner` : "Claim Planner"),
  robots: "noindex",
  referrer: "no-referrer",
});

const plan = computed(() => projectPlan(changes.value, cols.value, parts.value));
const activeLayer = ref(0);
const hidden = ref(new Set<number>());
const invisible = computed(() => {
  const all = new Set(hidden.value);
  for (const [child, parent] of Object.entries(parts.value)) {
    if (all.has(parent) || !plan.value.layers.has(parent)) all.add(Number(child));
  }
  return all;
});
const design = computed(() => visiblePlanCells(plan.value, invisible.value));
const {
  selected: reference,
  snapshot: actual,
  status: liveStatus,
} = useLiveClaimLayer(
  id,
  computed(() => live.value.filter((ref) => plan.value.layers.has(ref.layer))),
  grid,
  sync,
  authHeaders,
);
const liveOnly = ref(false);
watch(reference, () => {
  liveOnly.value = false;
});
const liveIds = computed(() => new Set(live.value.map((l) => l.layer)));
const liveLayout = computed(() =>
  actual.value ? projectLiveClaim(actual.value, grid.value) : undefined,
);
const comparison = computed(() =>
  liveLayout.value && !liveOnly.value ? compareClaim(liveLayout.value, design.value) : undefined,
);
const cells = computed(
  () =>
    comparison.value?.cells ??
    (liveOnly.value ? liveLayout.value?.cells : undefined) ??
    design.value,
);
const selectedClaim = ref<string>();
const track = ref(false);
const attaching = ref(false);
const growing = ref(false);
const apiPath = `/api/bitcraft/claim-plans/${encodeURIComponent(id)}`;
async function grow(x: number, z: number) {
  if (!canEdit.value || growing.value || syncError.value) return;
  growing.value = true;
  try {
    await $fetch(apiPath + "/grow", {
      baseURL: api,
      headers: authHeaders.value,
      method: "POST",
      body: { x, z, grid_version: grid.value.grid_version },
      retry: 0,
    });
    await sync();
  } catch (e) {
    editError.value =
      typeof (e as { data?: unknown }).data === "string"
        ? (e as { data: string }).data
        : "Could not extend the grid.";
  } finally {
    growing.value = false;
  }
}
async function attach() {
  if (!selectedClaim.value || attaching.value || locked.value) return;
  const liveLayer = track.value;
  attaching.value = true;
  editError.value = "";
  try {
    const layer = await $fetch<number>(apiPath + "/claim-layers", {
      baseURL: api,
      headers: authHeaders.value,
      method: "POST",
      retry: 1,
      retryStatusCodes: [408, 502, 504],
      body: {
        claim: selectedClaim.value,
        live: liveLayer,
        author: author.value,
        request_id: Array.from(crypto.getRandomValues(new Uint32Array(4))).join("-"),
      },
    });
    await sync();
    if (liveLayer) reference.value = layer;
    else if (plan.value.layers.has(layer)) selectLayer(layer);
  } catch (e) {
    editError.value =
      typeof (e as { data?: unknown }).data === "string"
        ? (e as { data: string }).data
        : "Could not import the claim layer.";
  } finally {
    attaching.value = false;
  }
}
const newLayer = ref("");
const field = ref<PlanField>("tile");
const erase = ref(false);
const tile = ref("1");
const marker = ref("");
const historyLimit = ref(30);
const history = computed(() => changes.value.slice(-historyLimit.value).reverse());
const layerNames = computed(
  () =>
    new Map([
      [0, "Ground"] as const,
      ...changes.value
        .filter((c) => c.kind === "layer" && c.reverts === null)
        .map((c) => [c.layer, c.value!] as const),
    ]),
);
const fieldNames = { tile: "Paving", claim: "Claim", building: "Building" };
const palette = usePavingPalette();
const paving = computed(() =>
  Array.from(PAVING_TILE_DETAILS, ([id, details]) => ({
    value: String(id),
    label: details.name,
    tier: details.tier,
    color: palette.value[id] ?? PAVING_TEXTURE_COLORS[id] ?? "#887c68",
  })),
);
const tools = [
  { field: "tile", label: "Paving", icon: "i-lucide-layers" },
  { field: "claim", label: "Claim", icon: "i-lucide-hexagon" },
  { field: "building", label: "Building", icon: "i-lucide-house" },
] as const;
const api = useRuntimeConfig().public.api.base;
const buildingChoice = ref<string>();
const rotation = ref(0);
const {
  data: catalog,
  execute: loadCatalog,
  status: catalogStatus,
} = useLazyFetch<{ id: number; name: string; icon_asset_name?: string; tier?: number | null }[]>(
  "/api/bitcraft/claim-plans/building-catalog",
  {
    baseURL: api,
    immediate: false,
    server: false,
  },
);
const buildingOptions = computed(() => [
  { value: "custom", label: "Custom one-hex marker" },
  ...(catalog.value ?? []).map((b) => ({
    value: String(b.id),
    label: b.name,
    asset: b.icon_asset_name,
    tier: b.tier,
  })),
]);
const description = computed(() =>
  catalog.value?.find((b) => String(b.id) === buildingChoice.value),
);
watch(field, (value) => {
  if (value === "building" && !catalog.value) void loadCatalog();
});
const {
  data: shape,
  execute: loadShape,
  status: shapeStatus,
} = useLazyFetch<{
  id: number;
  rotations: { cells: [number, number][]; perimeter: [number, number][] }[];
}>(() => `/api/bitcraft/claim-plans/building-catalog/${buildingChoice.value}`, {
  baseURL: api,
  immediate: false,
  watch: false,
  server: false,
});
watch(buildingChoice, (choice) => {
  if (choice && choice !== "custom") void loadShape();
});
const offsets = computed(() =>
  shape.value && shape.value.id === description.value?.id
    ? shape.value.rotations[rotation.value]
    : undefined,
);
const buildingName = computed(() =>
  buildingChoice.value === "custom" ? marker.value.trim() : (description.value?.name ?? ""),
);
const canPlaceBuilding = computed(
  () => buildingName.value && (buildingChoice.value === "custom" || offsets.value),
);
const locked = computed(
  () => !canEdit.value || !ready.value || !!syncError.value || !author.value.trim(),
);
const password = ref("");
const codeInput = ref("");
watch(canEdit, (allowed) => {
  if (allowed) codeInput.value = "";
});
watch(ready, (value) => {
  if (value) password.value = "";
});
const zoom = ref(1);
const pan = ref(false);
const wide = useMediaQuery("(min-width: 48rem)");
const toolsOpen = ref(wide.value);
function returnToBoard(value: string) {
  if (!wide.value && value !== "custom") toolsOpen.value = false;
}
const panels = [
  { id: "layers", label: "Layers", icon: "i-lucide-layers" },
  { id: "history", label: "History", icon: "i-lucide-history" },
  { id: "plan", label: "Plan details", icon: "i-lucide-info" },
] as const;
type Panel = (typeof panels)[number]["id"];
const panel = ref<Panel | null>(null);

function toggleTools() {
  toolsOpen.value = !toolsOpen.value;
  if (toolsOpen.value && !wide.value) panel.value = null;
}
function togglePanel(id: Panel) {
  panel.value = panel.value === id ? null : id;
  if (panel.value && !wide.value) toolsOpen.value = false;
}
watch(wide, (isWide) => {
  if (!isWide && panel.value) toolsOpen.value = false;
});

watch(
  () => plan.value.layers,
  (layers) => {
    if (!layers.has(activeLayer.value)) selectLayer(0);
  },
);

function selectLayer(layer: number) {
  const parent = parts.value[layer];
  if (parent !== undefined) hidden.value.delete(parent);
  hidden.value.delete(layer);
  activeLayer.value = layer;
}
function toggleLayer(layer: number) {
  if (hidden.value.has(layer)) hidden.value.delete(layer);
  else hidden.value.add(layer);
}
async function addLayer() {
  const name = newLayer.value.trim();
  if (!name) return;
  newLayer.value = "";
  const revision = await submit({ type: "layer", name });
  if (revision !== undefined && plan.value.layers.has(revision)) selectLayer(revision);
  else if (revision === undefined && !newLayer.value) newLayer.value = name;
}
function deleteLayer(layer: number, label: string) {
  if (layer === 0 || locked.value) return;
  const group = Object.values(parts.value).includes(layer);
  const scope = group ? " and its child layers" : "";
  if (window.confirm(`Delete “${label}”${scope} from this plan? You can undo this in History.`)) {
    void submit({ type: "delete_layer", layer });
  }
}
const shortcuts = computed(() => shortcutTargets(changes.value, editor.value, plan.value));
function shortcut(redo: boolean) {
  const revision = redo ? shortcuts.value.redo : shortcuts.value.undo;
  if (!locked.value && revision !== undefined)
    void submit({ type: redo ? "redo" : "revert", revision });
}

function keydown(event: KeyboardEvent) {
  if (
    event.defaultPrevented ||
    event.isComposing ||
    event.altKey ||
    !(event.ctrlKey || event.metaKey)
  )
    return;
  if (
    event
      .composedPath()
      .some(
        (el) =>
          el instanceof HTMLElement &&
          (el.isContentEditable ||
            el.matches(
              "textarea, [role=textbox], input:not([type]), input:is([type=text], [type=search], [type=email], [type=url], [type=password], [type=number], [type=tel])",
            )),
      )
  )
    return;
  const key = event.key.toLowerCase();
  if (key !== "z" && key !== "y") return;
  event.preventDefault();
  shortcut(key === "y" || event.shiftKey);
}
onMounted(() => window.addEventListener("keydown", keydown));
onBeforeUnmount(() => window.removeEventListener("keydown", keydown));

const brushValue = computed(() => {
  if (erase.value) return null;
  if (field.value === "claim") return "claimed";
  if (field.value === "building") return buildingName.value;
  return tile.value;
});
const brush = computed(() => ({
  layer: activeLayer.value,
  field: field.value,
  value: brushValue.value,
  plan: plan.value,
  gridVersion: grid.value.grid_version,
  offsets: offsets.value,
  description: description.value,
  rotation: rotation.value,
}));
// Capture the layer and versions seen at pointer-down. A remote edit mid-drag
// must participate in the server's conflict check rather than being overwritten.
let stroke: typeof brush.value;
function beginStroke() {
  stroke = brush.value;
}
function preview(index: number): PlanAppearance {
  const key = hexKey(index, cols.value);
  const cell: PlanAppearance = { ...cells.value.get(key) };
  delete cell[stroke.field];
  for (const layer of plan.value.layers.keys()) {
    if (invisible.value.has(layer)) continue;
    const value =
      layer === stroke.layer
        ? stroke.value
        : plan.value.cells.get(layer)?.get(key)?.[stroke.field]?.value;
    if (value != null) cell[stroke.field] = { value };
  }
  return cell;
}
function footprintAt(anchor: number, tool = brush.value) {
  const layer = tool.plan.cells.get(tool.layer);
  if (tool.value === null) {
    const current = layer?.get(hexKey(anchor, cols.value))?.building;
    return {
      cells: current?.value ? (current.cells ?? [anchor]) : [],
      perimeter: current?.perimeter ?? [],
      error: undefined,
    };
  }
  const { cells, outside } = buildingCells(
    anchor,
    tool.offsets?.cells ?? [[0, 0]],
    cols.value,
    rows.value,
  );
  const perimeter = buildingCells(anchor, tool.offsets?.perimeter ?? [], cols.value, rows.value);
  const occupied =
    [...cells, ...perimeter.cells].some(
      (i) => layer?.get(hexKey(i, cols.value))?.building?.value,
    ) || cells.some((i) => tool.plan.clearance.get(tool.layer)?.has(i));
  return {
    cells,
    perimeter: perimeter.cells,
    error:
      outside || perimeter.outside
        ? "The entire building must fit on the board."
        : occupied
          ? "This footprint overlaps another building or its clearance on this layer."
          : undefined,
  };
}
function paint(indices: number[]) {
  if (stroke.gridVersion !== grid.value.grid_version) {
    editError.value = "The board grew. Please repeat the stroke.";
    return;
  }
  const { layer, field, value, plan } = stroke;
  const anchor = indices[0];
  if (anchor === undefined) return;
  let building;
  if (field === "building") {
    const footprint = footprintAt(anchor, stroke);
    if (footprint.error) {
      editError.value = footprint.error;
      return;
    }
    indices = footprint.cells;
    if (stroke.description && value !== null)
      building = {
        id: stroke.description.id,
        direction: stroke.rotation * 2,
        perimeter: footprint.perimeter,
        x: anchor % cols.value,
        z: Math.floor(anchor / cols.value),
      };
  }
  const cells = indices.flatMap((index) => {
    const previous = plan.cells.get(layer)?.get(hexKey(index, cols.value))?.[field];
    return (previous?.value ?? null) === value
      ? []
      : [{ index, expected: previous?.revision ?? 0 }];
  });
  if (cells.length && value !== "")
    void submit({ type: "brush", layer, field, value, cells, building });
}
function describe(change: PlanChange) {
  if (change.reverts !== null)
    return `${change.redo ? "Restored" : "Undid"} edit ${change.reverts < 0 ? "(saving)" : "#" + change.reverts}`;
  if (change.kind === "delete_layer")
    return `Deleted layer: ${layerNames.value.get(change.layer) ?? change.layer}`;
  if (change.kind === "layer") return `Added layer: ${change.value}`;
  if (change.building_id != null)
    return `${change.value} at (${change.x}, ${change.z}) · ${change.cells?.length ?? 1} hexes · ${Math.floor((change.direction ?? 0) / 2) * 60}°`;
  const position =
    (change.cells?.length ?? 0) > 1
      ? `${change.cells!.length} hexes`
      : `(${change.x}, ${change.z})`;
  if (change.value === null)
    return `Cleared ${fieldNames[change.kind].toLowerCase()} at ${position}`;
  if (change.kind === "claim") return `Claimed ${position}`;
  const label =
    change.kind === "tile"
      ? (PAVING_TILE_DETAILS.get(Number(change.value))?.name ?? "Paving")
      : change.value;
  return `${label} at ${position}`;
}
</script>

<template>
  <div class="relative isolate h-full w-full overflow-hidden bg-muted">
    <div v-if="!ready" class="grid h-full place-content-center gap-2 text-center">
      <h1 class="text-xl font-semibold">Claim Planner</h1>
      <p role="status" class="text-muted">{{ syncError || "Opening plan…" }}</p>
      <form v-if="needsPassword" class="grid gap-2" @submit.prevent="unlock(password)">
        <UFormField label="Link password"
          ><UInput type="password" v-model="password" autocomplete="current-password" required
        /></UFormField>
        <UButton type="submit" :loading="unlocking" :disabled="!password">Unlock plan</UButton>
        <p v-if="unlockError" role="alert" class="text-error">{{ unlockError }}</p>
      </form>
      <NuxtLink to="/tools/claim-planner" class="text-sm text-primary">Back to plans</NuxtLink>
    </div>
    <template v-else>
      <ClaimPlannerBoard
        :cells="cells"
        :cols="cols"
        :grid-x="grid.grid_x"
        :grid-z="grid.grid_z"
        :comparison="liveOnly ? undefined : comparison?.marks"
        @near-edge="grow"
        :rows="rows"
        :building-preview="
          canEdit && !liveOnly && field === 'building' && (erase || canPlaceBuilding)
            ? footprintAt
            : undefined
        "
        :disabled="locked || liveOnly || (!erase && field === 'building' && !canPlaceBuilding)"
        :drag="field !== 'building'"
        :preview="preview"
        v-model:zoom="zoom"
        :pan="pan || !canEdit"
        @start="beginStroke"
        @stroke="paint"
      />

      <aside class="planner-side left-2 items-start sm:left-4" aria-label="Editing tools">
        <div class="planner-bar">
          <UButton
            icon="i-lucide-paintbrush"
            color="neutral"
            :variant="toolsOpen ? 'soft' : 'ghost'"
            :aria-expanded="toolsOpen"
            aria-controls="planner-tools"
            @click="toggleTools"
            >Tools</UButton
          >
        </div>
        <div v-show="toolsOpen" id="planner-tools" class="planner-panel w-64 space-y-4">
          <fieldset v-if="canEdit" class="space-y-3">
            <legend class="mb-1 font-semibold">Placement</legend>
            <div role="group" aria-label="Placement tool" class="grid grid-cols-3 gap-1">
              <UButton
                v-for="tool in tools"
                :key="tool.field"
                class="flex-col justify-center"
                size="sm"
                :color="field === tool.field ? 'primary' : 'neutral'"
                :variant="field === tool.field ? 'soft' : 'ghost'"
                :icon="tool.icon"
                :aria-pressed="field === tool.field"
                @click="field = tool.field"
                >{{ tool.label }}</UButton
              >
            </div>
            <UCheckbox v-model="erase" label="Erase selected type" />
            <ClaimPlannerPlacementPicker
              v-if="field === 'tile' && !erase"
              v-model="tile"
              kind="paving"
              label="Paving material"
              :items="paving"
              @pick="returnToBoard"
            />
            <template v-if="field === 'building' && !erase">
              <ClaimPlannerPlacementPicker
                v-model="buildingChoice"
                kind="building"
                label="Player-buildable building"
                :items="buildingOptions"
                :loading="catalogStatus === 'pending'"
                @pick="returnToBoard"
              />
              <UButton v-if="catalogStatus === 'error'" variant="link" @click="loadCatalog()"
                >Retry player building catalog</UButton
              >
              <UInput
                v-if="buildingChoice === 'custom'"
                v-model="marker"
                aria-label="Marker name"
                maxlength="100"
                placeholder="Marker name"
                class="w-full"
              />
              <UFormField
                v-if="description"
                label="Rotation"
                :description="
                  offsets
                    ? `${offsets.cells.length} occupied · ${offsets.perimeter.length} clearance hexes`
                    : 'Loading footprint…'
                "
              >
                <USelect
                  v-model="rotation"
                  :items="[0, 1, 2, 3, 4, 5].map((r) => ({ value: r, label: r * 60 + '°' }))"
                />
              </UFormField>
              <UButton
                v-if="description && shapeStatus === 'error'"
                variant="link"
                @click="loadShape()"
                >Retry footprint</UButton
              >
            </template>
          </fieldset>

          <p v-if="canEdit" class="text-xs text-muted">
            Move near a board edge to add room in that direction.
          </p>
          <p v-if="canEdit" class="text-xs text-muted">
            Editing layer: <strong>{{ plan.layers.get(activeLayer) }}</strong>
          </p>
          <fieldset class="space-y-2 border-t border-default pt-2">
            <legend class="pr-2 text-sm font-semibold">View</legend>
            <label class="flex items-center gap-2 text-sm"
              >Zoom
              <input
                v-model.number="zoom"
                class="min-w-0 flex-1"
                type="range"
                :min="minBoardZoom(cols, rows)"
                :max="maxBoardZoom(cols, rows)"
                step="0.01"
              />
              <span class="w-10 text-right text-xs tabular-nums"
                >{{ Math.round(zoom * 100) }}%</span
              >
            </label>
            <UCheckbox v-if="canEdit" v-model="pan" label="Touch pan" />
          </fieldset>
          <p v-if="canEdit" class="text-xs text-muted">
            {{
              field === "building"
                ? "Click to place the outlined footprint, or erase a building by clicking any occupied hex."
                : "Drag to brush across hexes. One stroke is one edit."
            }}
            Use the wheel to zoom and drag with the middle mouse button to pan. Use arrow keys and
            Enter to place with the keyboard.
          </p>
        </div>
      </aside>

      <aside class="planner-side right-2 items-end sm:right-4" aria-label="Plan controls">
        <div class="planner-bar">
          <UButton
            v-if="canEdit"
            icon="i-lucide-undo-2"
            color="neutral"
            variant="ghost"
            aria-label="Undo (Ctrl+Z)"
            title="Undo (Ctrl+Z)"
            :disabled="locked || shortcuts.undo === undefined"
            @click="shortcut(false)"
          />
          <UButton
            v-if="canEdit"
            icon="i-lucide-redo-2"
            color="neutral"
            variant="ghost"
            aria-label="Redo (Ctrl+Y)"
            title="Redo (Ctrl+Y)"
            :disabled="locked || shortcuts.redo === undefined"
            @click="shortcut(true)"
          />
          <span class="mx-0.5 h-5 border-l border-default" aria-hidden="true" />
          <UButton
            v-for="item in panels"
            :key="item.id"
            :icon="item.icon"
            :color="panel === item.id ? 'primary' : 'neutral'"
            :variant="panel === item.id ? 'soft' : 'ghost'"
            :aria-label="item.label"
            :title="item.label"
            :aria-expanded="panel === item.id"
            aria-controls="planner-inspector"
            @click="togglePanel(item.id)"
            ><span class="hidden lg:inline">{{ item.label }}</span></UButton
          >
        </div>
        <div v-if="panel" id="planner-inspector" :key="panel" class="planner-panel w-72 space-y-3">
          <template v-if="panel === 'layers'">
            <fieldset>
              <legend class="font-semibold">Layers</legend>
              <p class="mb-2 text-xs text-muted">
                {{
                  canEdit ? "Select a layer to edit." : "Show or hide layers to explore the plan."
                }}
                Newer design layers appear on top.
              </p>
              <div
                v-for="[layer, label] in Array.from(plan.layers).reverse()"
                :key="layer"
                class="flex items-center justify-between gap-2 py-1"
              >
                <label class="flex min-w-0 items-center gap-2">
                  <input
                    v-if="canEdit && !liveIds.has(layer)"
                    type="radio"
                    name="active-layer"
                    :checked="activeLayer === layer"
                    @change="selectLayer(layer)"
                  />
                  <span class="truncate"
                    >{{ parts[layer] ? plan.layers.get(parts[layer]!) + " / " : "" }}{{ label
                    }}{{ liveIds.has(layer) ? " · Live" : "" }}</span
                  >
                </label>
                <UButton
                  v-if="liveIds.has(layer)"
                  size="xs"
                  variant="ghost"
                  :aria-pressed="reference === layer"
                  @click="reference = reference === layer ? null : layer"
                  >{{ reference === layer ? "Hide live" : "Compare" }}</UButton
                >
                <UButton
                  v-else
                  size="xs"
                  color="neutral"
                  variant="ghost"
                  :icon="invisible.has(layer) ? 'i-lucide-eye-off' : 'i-lucide-eye'"
                  :disabled="
                    (canEdit && (layer === activeLayer || parts[activeLayer] === layer)) ||
                    (parts[layer] !== undefined && invisible.has(parts[layer]!))
                  "
                  :aria-label="`${hidden.has(layer) ? 'Show' : 'Hide'} ${label}`"
                  @click="toggleLayer(layer)"
                />
                <UButton
                  v-if="canEdit && layer !== 0"
                  size="xs"
                  color="error"
                  variant="ghost"
                  icon="i-lucide-trash-2"
                  :aria-label="`Delete ${label}`"
                  :title="`Delete ${label}`"
                  :disabled="locked || layer < 0"
                  @click="deleteLayer(layer, label)"
                />
              </div>
              <form v-if="canEdit" class="mt-2 flex gap-1" @submit.prevent="addLayer">
                <UInput
                  v-model="newLayer"
                  class="min-w-0 flex-1"
                  aria-label="New layer name"
                  maxlength="40"
                  placeholder="New layer name"
                />
                <UButton type="submit" :disabled="locked || !newLayer.trim()">Add</UButton>
              </form>
            </fieldset>
            <div v-if="reference !== null" class="space-y-1 text-xs">
              <strong>{{ liveStatus }}</strong>
              <UCheckbox v-model="liveOnly" label="Show live layout only" />
              <p v-if="!liveOnly">
                Building outlines: <span class="text-green-500">green = correct</span>,
                <span class="text-amber-500">amber = planned only</span>,
                <span class="text-sky-500">blue = live only</span>,
                <span class="text-red-500">red = different</span>. Hide design layers to compare
                alternatives.
              </p>
            </div>
            <form
              v-if="canEdit"
              class="space-y-2 border-t border-default pt-2"
              @submit.prevent="attach"
            >
              <strong>Import a claim layer</strong>
              <ClaimPlannerClaimPicker v-model="selectedClaim" />
              <UCheckbox v-model="track" label="Track live layout (read-only)" />
              <UButton
                type="submit"
                :disabled="locked || !selectedClaim || attaching"
                :loading="attaching"
              >
                {{ track ? "Add live layer" : "Import editable layer" }}
              </UButton>
            </form>
          </template>
          <template v-else-if="panel === 'history'">
            <h2 class="font-semibold">Change history</h2>
            <p v-if="canEdit" class="mt-1 text-sm text-muted">
              {{
                changes.length
                  ? "Undo or restore a stroke without overwriting later edits. Keyboard shortcuts follow your own edit history."
                  : "No edits yet. Place a tile to start the history."
              }}
            </p>
            <p v-else-if="!changes.length" class="text-sm text-muted">No edits yet.</p>
            <ol class="mt-2 divide-y divide-default">
              <li
                v-for="change in history"
                :key="change.revision"
                class="flex flex-wrap items-center justify-between gap-2 py-2 text-sm"
              >
                <div>
                  <span class="mr-2 text-muted">{{
                    change.revision > 0 ? "#" + change.revision : "Saving…"
                  }}</span
                  >{{ describe(change) }}
                  <p class="text-xs text-muted">
                    {{ layerNames.get(change.layer) }} · {{ change.author }} ·
                    {{ new Date(change.created_at).toLocaleString() }}
                  </p>
                </div>
                <UButton
                  v-if="canEdit && plan.reverted.has(change.revision)"
                  variant="ghost"
                  icon="i-lucide-redo-2"
                  size="xs"
                  :disabled="locked || !canToggleChange(change, plan)"
                  @click="submit({ type: 'redo', revision: change.revision })"
                  >Restore</UButton
                >
                <UButton
                  v-else-if="canEdit && change.reverts === null"
                  variant="ghost"
                  icon="i-lucide-undo-2"
                  size="xs"
                  :disabled="locked || !canToggleChange(change, plan)"
                  @click="submit({ type: 'revert', revision: change.revision })"
                  >Undo</UButton
                >
              </li>
            </ol>
            <UButton
              v-if="history.length < changes.length"
              variant="subtle"
              class="mt-2"
              @click="historyLimit += 30"
              >Show older changes</UButton
            >
          </template>
          <template v-else-if="panel === 'plan'">
            <h2 class="font-semibold">Plan details</h2>
            <UFormField
              v-if="canEdit"
              label="Your name in history"
              :error="!author.trim() && 'Enter a name to edit.'"
            >
              <UInput v-model="author" maxlength="40" class="w-full" />
            </UFormField>
            <form v-if="needsEditCode" class="space-y-2" @submit.prevent="enterEditCode(codeInput)">
              <UFormField
                label="Plan edit code"
                help="Ask the plan manager for the code to edit on this device."
              >
                <UInput
                  type="password"
                  v-model="codeInput"
                  autocomplete="off"
                  spellcheck="false"
                  class="w-full"
                />
              </UFormField>
              <UButton type="submit" :disabled="!codeInput.trim()" :loading="checkingCode"
                >Unlock editing</UButton
              >
              <p v-if="codeError" role="alert" class="text-error">{{ codeError }}</p>
            </form>
            <details v-if="role === 'owner' && editCode" class="text-sm">
              <summary class="cursor-pointer">Show plan edit code</summary>
              <code class="block select-all break-all py-2">{{ editCode }}</code>
              Send this code separately to people with an edit link.
            </details>
            <ClaimPlannerSharing
              v-if="role && !needsEditCode"
              :id="id"
              :role="role"
              :headers="authHeaders"
            />

            <NuxtLink to="/tools/claim-planner#import-claim" class="block text-sm text-primary"
              >Import a live claim as a new plan</NuxtLink
            >
            <NuxtLink to="/tools/claim-planner" class="block text-sm text-primary"
              >← Back to plans</NuxtLink
            >
          </template>
        </div>
      </aside>

      <div
        class="pointer-events-none absolute bottom-3 left-3 max-w-[48%] rounded-lg border border-default bg-default/95 px-3 py-1.5 shadow-sm"
      >
        <h1 class="truncate text-sm font-semibold" :title="name">{{ name }}</h1>
        <p role="status" class="text-xs text-muted">
          {{ role === "view" ? "Read-only · " : ""
          }}{{ syncError || (saving ? "Saving edit…" : "Synced") }}
        </p>
        <UButton
          v-if="needsEditCode"
          class="pointer-events-auto"
          size="xs"
          variant="link"
          @click="
            panel = 'plan';
            if (!wide) toolsOpen = false;
          "
          >Enter edit code</UButton
        >
        <p v-if="editError" role="alert" class="text-xs text-error">{{ editError }}</p>
      </div>
    </template>
  </div>
</template>

<style scoped>
@reference "~/assets/css/main.css";
.planner-side {
  @apply pointer-events-none absolute top-2 bottom-16 flex max-w-[calc(100%-1rem)] flex-col gap-2 sm:top-4;
}
.planner-bar,
.planner-panel {
  @apply pointer-events-auto rounded-xl border border-default bg-default shadow-md;
}
.planner-bar {
  @apply flex shrink-0 items-center p-1;
}
.planner-panel {
  @apply min-h-0 max-w-full overflow-y-auto overscroll-contain p-4;
}
</style>
