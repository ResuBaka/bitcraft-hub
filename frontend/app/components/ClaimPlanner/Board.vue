<script setup lang="ts">
import {
  terrainAt,
  terrainKind,
  terrainDescription,
  type TERRAIN_COLORS,
  type ClaimTerrain,
  type ClaimSurroundings,
} from "~/utils/claimTerrain";
import { boxIndices, selectionPath } from "~/utils/claimSelection";
import { buildingGeometry } from "~/utils/claimBuildingOutline";
import type { ComparisonCell } from "~/utils/claimLayers";
import { pavingMarks, waterRipples } from "~/utils/claimMaterialMarks";
import { useDevicePixelRatio, useElementSize } from "@vueuse/core";
import { hexKey, type PlanCell, type PlanAppearance } from "~/utils/claimPlanner";
import {
  bigHexAt,
  bigHexCells,
  boardHeight,
  boardWidth,
  HEX_WIDTH,
  HEX_OUTLINE as outline,
  maxBoardZoom,
  minBoardZoom,
  hexAt,
  hexCenter,
  traceBrush,
  type BrushPoint,
} from "~/utils/claimBrush";
import { PAVING_TILE_DETAILS } from "~/utils/pavingPreviewCatalog";

type MovePreview = {
  anchor?: number;
  occupied: ReadonlySet<number>;
  perimeter: ReadonlySet<number>;
};
const props = defineProps<{
  cells: Map<string, PlanCell>;
  terrain?: ClaimTerrain;
  surroundings?: ClaimSurroundings;
  viewingTerrain: boolean;
  terrainStyle: { fills: typeof TERRAIN_COLORS; ripple: string };
  pavingStyle: { fill: (id: number) => string; seam: string };
  surroundingPaving?: ReadonlyMap<number, string>;
  gridX: number;
  gridZ: number;
  comparison?: Map<string, ComparisonCell>;
  cols: number;
  rows: number;
  bigHexOrigin?: readonly [number, number];
  buildingPreview?: (index: number) => { cells: number[]; perimeter: number[]; error?: string };
  preview: (index: number) => PlanAppearance;
  disabled: boolean;
  selecting: boolean;
  moveSource?: MovePreview;
  dragSource?: MovePreview;
  highlighted: ReadonlySet<number>;
  drag: boolean;
  pan: boolean;
}>();
const { pixelRatio } = useDevicePixelRatio();
const zoom = defineModel<number>("zoom", { required: true });
const emit = defineEmits<{
  moveSelection: [from: number, to: number];
  cancelMove: [];
  pick: [indices: number[], extend: boolean];
  clearSelection: [];
  start: [];
  stroke: [indices: number[]];
  nearEdge: [x: number, z: number];
}>();
const mode = useColorMode();
const canvas = ref<HTMLCanvasElement>();
const viewport = ref<HTMLDivElement>();
const { width, height } = useElementSize(viewport);
const gridWidth = computed(() => boardWidth(props.cols));
const gridHeight = computed(() => boardHeight(props.rows));
// Keep the initial fit when rows are added: a stationary pointer stays over the same world hex.
const initialCols = props.cols,
  initialRows = props.rows;
const margin = computed(() => props.surroundings?.margin ?? 0);
const scale = computed(() => {
  const w = width.value / boardWidth(initialCols + 2 * margin.value),
    h = height.value / boardHeight(initialRows + 2 * margin.value);
  const fit =
    margin.value || initialCols > 32 || initialRows > 32
      ? Math.max(0.01, Math.min(w, h))
      : Math.max(0.65, w, h);
  return zoom.value * fit;
});
const selected = ref(Math.floor(props.rows / 2) * props.cols + Math.floor((props.cols - 1) / 2));
const center = computed(() => hexCenter(selected.value, props.cols));
const info = computed(() => {
  const cell = props.cells.get(hexKey(selected.value, props.cols));
  const nearby = props.surroundingPaving?.get(selected.value);
  const paving = cell?.tile?.value ?? nearby;
  const comparison = props.comparison?.get(hexKey(selected.value, props.cols));
  return [
    `Hex (${selected.value % props.cols}, ${Math.floor(selected.value / props.cols)})`,
    terrainDescription(props.terrain, selected.value),
    paving && (PAVING_TILE_DETAILS.get(Number(paving))?.name ?? `Paving #${paving}`),
    nearby && !cell?.tile?.value && "Surrounding paving",
    cell?.claim?.value && "Claimed",
    cell?.building?.value,
    comparison?.status &&
      {
        match: "Matches live",
        planned: "Planned only",
        live: "Live only",
        different: `Different · live: ${comparison.actual}`,
      }[comparison.status],
  ]
    .filter(Boolean)
    .join(" · ");
});
const half = HEX_WIDTH / 2;
const hex = new Path2D(outline);
const ghost = computed(() => props.buildingPreview?.(selected.value));
function outlines(indices: number[] | undefined) {
  return indices
    ?.map((i) => {
      const { x, y } = hexCenter(i, props.cols);
      return `M${x},${y - 20}l${half},10v20l${-half},10l${-half},-10v-20Z`;
    })
    .join(" ");
}
const ghostPath = computed(() => outlines(ghost.value?.cells));
const perimeterPath = computed(() => outlines(ghost.value?.perimeter));
interface Surface {
  ctx: CanvasRenderingContext2D;
  stampScale: number;
  closeUp: boolean;
  stamps: Map<string, HTMLCanvasElement>;
}
let overview: Surface | undefined;
const buildings = computed(() => buildingGeometry(props.cells));
const borderPaths = new Map<number, Path2D>();
function borderPath(mask: number) {
  let path = borderPaths.get(mask);
  if (!path) {
    const vertices = [
      [0, -20],
      [half, -10],
      [half, 10],
      [0, 20],
      [-half, 10],
      [-half, -10],
    ];
    path = new Path2D();
    for (let side = 0; side < 6; side++) {
      if (!(mask & (1 << side))) continue;
      const a = vertices[side]!,
        b = vertices[(side + 1) % 6]!;
      path.moveTo(a[0]!, a[1]!);
      path.lineTo(b[0]!, b[1]!);
    }
    borderPaths.set(mask, path);
  }
  return path;
}
let empty = "",
  edge = "";
let lastPoint: BrushPoint | undefined;
let pointer: number | undefined;
const selectionStart = ref<number>();
let extendSelection = false;
const moveGrab = ref<number>();
let dragCandidate: MovePreview | undefined;
const draggingSelection = shallowRef<MovePreview>();
const movePaths = computed(() => {
  const preview = props.moveSource ?? draggingSelection.value;
  return (
    preview && {
      footprint: selectionPath(preview.occupied, props.cols),
      perimeter: selectionPath(preview.perimeter, props.cols),
    }
  );
});
const moveTransform = computed(() => {
  const anchor = draggingSelection.value
    ? selectionStart.value
    : (moveGrab.value ?? props.moveSource?.anchor);
  if (anchor === undefined) return;
  const from = hexCenter(anchor, props.cols);
  return `translate(${center.value.x - from.x} ${center.value.y - from.y}) scale(${half} 10)`;
});
watch(
  () => props.moveSource,
  (source) => {
    if (pointer !== undefined) finish(false);
    if (source?.anchor !== undefined) {
      selected.value = source.anchor;
      canvas.value?.focus({ preventScroll: true });
    }
  },
);
const marquee = computed(() => {
  if (
    draggingSelection.value ||
    selectionStart.value === undefined ||
    selectionStart.value === selected.value
  )
    return;
  const from = hexCenter(selectionStart.value, props.cols);
  const to = center.value;
  return {
    x: Math.min(from.x, to.x) - half / 2,
    y: Math.min(from.y, to.y) - 10,
    width: Math.abs(from.x - to.x) + half,
    height: Math.abs(from.y - to.y) + 20,
  };
});
const visited = new Set<number>();

// Paint in logical coordinates, either into a reusable stamp or directly onto
// the viewport at extreme magnification (where scaling a sprite would blur).
function drawHex(
  ctx: CanvasRenderingContext2D,
  closeUp: boolean,
  color: string,
  mark: Path2D | undefined,
  claimed: boolean,
  building: boolean,
  border: number,
  diff: ComparisonCell["status"],
  highlighted: boolean,
) {
  ctx.fillStyle = color;
  ctx.fill(hex);
  // Cover resampling seams between colored hexes. A high-contrast hairline
  // on every distant hex aliases into stripes across otherwise uniform terrain.
  ctx.strokeStyle = color;
  ctx.lineWidth = closeUp ? 1 : 2;
  ctx.stroke(hex);
  if (mark) {
    ctx.save();
    ctx.clip(hex);
    ctx.strokeStyle = mark === waterRipples ? props.terrainStyle.ripple : props.pavingStyle.seam;
    ctx.lineWidth = 0.85;
    ctx.lineCap = "round";
    ctx.stroke(mark);
    ctx.restore();
  }
  if (closeUp || color === empty) {
    ctx.strokeStyle = edge;
    ctx.globalAlpha = closeUp && color === empty ? 0.7 : 0.32;
    ctx.lineWidth = 0.9;
    ctx.stroke(hex);
    ctx.globalAlpha = 1;
  }
  if (claimed) {
    ctx.save();
    if (closeUp) {
      ctx.scale(0.91, 0.91);
      ctx.strokeStyle = mode.value === "dark" ? "rgba(91,210,212,.72)" : "rgba(8,145,163,.70)";
      ctx.lineWidth = building ? 0.85 : 1.45;
      ctx.stroke(hex);
    } else {
      ctx.fillStyle = "rgba(32,172,184,.22)";
      ctx.fill(hex);
    }
    ctx.restore();
  }
  if (building) {
    ctx.fillStyle = "rgba(199, 144, 60, .45)";
    ctx.fill(hex);
    if (border) {
      ctx.save();
      // Keep both strokes inside their owner so neighboring cell repaints cannot erase them.
      ctx.clip(hex);
      const path = borderPath(border);
      ctx.lineJoin = "round";
      ctx.lineCap = "round";
      ctx.strokeStyle = "#53371d";
      ctx.lineWidth = 5;
      ctx.stroke(path);
      ctx.strokeStyle = "#ffe2a3";
      ctx.lineWidth = 2.3;
      ctx.stroke(path);
      ctx.restore();
    }
  }
  if (diff) {
    ctx.save();
    ctx.scale(0.76, 0.76);
    ctx.strokeStyle = {
      match: "#22c55e",
      planned: "#f59e0b",
      live: "#38bdf8",
      different: "#ef4444",
    }[diff];
    ctx.lineWidth = 4;
    ctx.stroke(hex);
    ctx.restore();
  }
  if (highlighted) {
    ctx.fillStyle = "rgba(56,189,248,.42)";
    ctx.fill(hex);
    ctx.scale(0.9, 0.9);
    ctx.lineWidth = 2;
    ctx.strokeStyle = "#075985";
    ctx.stroke(hex);
    ctx.scale(0.92, 0.92);
    ctx.strokeStyle = "#e0f2fe";
    ctx.stroke(hex);
  }
}

function paintCell(surface: Surface, index: number, cell: PlanAppearance | undefined) {
  const { ctx: context, stampScale } = surface;
  const key = hexKey(index, props.cols);
  const { x, y } = hexCenter(index, props.cols);
  const building = cell?.building?.value;
  const diff = props.comparison?.get(key)?.status;
  const border = building
    ? (buildings.value.borders.get(key) ?? (cell?.building?.cells ? 0 : 63))
    : 0;
  const natural = terrainAt(props.terrain, index);
  const tile = cell?.tile?.value ?? props.surroundingPaving?.get(index);
  const color = tile
    ? props.pavingStyle.fill(Number(tile))
    : natural
      ? props.terrainStyle.fills[terrainKind(natural[1])]
      : empty;
  let mark: Path2D | undefined;
  if (surface.closeUp) {
    if (tile) mark = pavingMarks.get(Number(tile));
    else if (natural && natural[1] > 0) mark = waterRipples;
  }
  const claimed = !!cell?.claim?.value;
  const highlighted = props.highlighted.has(index);
  if (stampScale > 4) {
    context.save();
    context.translate(x, y);
    drawHex(context, surface.closeUp, color, mark, claimed, !!building, border, diff, highlighted);
    context.restore();
  } else {
    const cacheKey = [
      color,
      surface.closeUp ? tile : "",
      mark === waterRipples,
      claimed,
      !!building,
      diff,
      border,
      highlighted,
    ].join("|");
    let stamp = surface.stamps.get(cacheKey);
    if (!stamp) {
      stamp = document.createElement("canvas");
      stamp.width = Math.ceil((HEX_WIDTH + 4) * stampScale);
      stamp.height = Math.ceil(44 * stampScale);
      const ctx = stamp.getContext("2d")!;
      ctx.setTransform(stampScale, 0, 0, stampScale, stamp.width / 2, stamp.height / 2);
      drawHex(ctx, surface.closeUp, color, mark, claimed, !!building, border, diff, highlighted);
      const limit = Math.floor((8 * 1024 * 1024) / (4 * stamp.width * stamp.height));
      if (surface.stamps.size >= limit) surface.stamps.delete(surface.stamps.keys().next().value!);
      surface.stamps.set(cacheKey, stamp);
    }
    const w = stamp.width / stampScale,
      h = stamp.height / stampScale;
    context.drawImage(stamp, x - w / 2, y - h / 2, w, h);
  }
  // Footprint contours read at a distance; keep a symbol for legacy point markers.
  if (!surface.closeUp && building && !cell?.building?.cells?.length) {
    context.save();
    context.translate(x, y);
    context.lineWidth = 1;
    context.fillStyle = "#382e22";
    context.strokeStyle = "#fde68a";
    context.beginPath();
    context.moveTo(-11, 0);
    context.lineTo(0, -10);
    context.lineTo(11, 0);
    context.lineTo(11, 10);
    context.lineTo(-11, 10);
    context.closePath();
    context.fill();
    context.stroke();
    context.restore();
  }
}

function resetSurface() {
  const el = canvas.value;
  if (!el || !width.value || !height.value) return;
  // The overview only needs to be sharp up to the start of close-up detail.
  const resolution = Math.min(
    Math.max(1, pixelRatio.value),
    4096 / gridWidth.value,
    4096 / gridHeight.value,
  );
  el.width = Math.max(1, Math.round(gridWidth.value * resolution));
  el.height = Math.max(1, Math.round(gridHeight.value * resolution));
  const context = el.getContext("2d");
  if (!context) return;
  const sx = el.width / gridWidth.value,
    sy = el.height / gridHeight.value;
  context.setTransform(sx, 0, 0, sy, 0, 0);
  const style = getComputedStyle(el);
  empty = style.getPropertyValue("--ui-bg-elevated");
  edge = style.getPropertyValue("--ui-border-accented");
  overview = {
    closeUp: false,
    ctx: context,
    stampScale: Math.max(1, resolution),
    stamps: new Map(),
  };

  // Every empty row is identical apart from its odd-row offset. Blit one row
  // instead of visiting the board's entire bounding rectangle.
  const strip = document.createElement("canvas");
  const margin = 1;
  strip.width = Math.ceil((props.cols * HEX_WIDTH + 2 * margin) * sx);
  strip.height = Math.ceil((40 + 2 * margin) * sy);
  const row = strip.getContext("2d")!;
  row.setTransform(sx, 0, 0, sy, margin * sx, margin * sy);

  for (let col = 0; col < props.cols; col++) {
    row.save();
    row.translate((col + 0.5) * HEX_WIDTH, 20);
    drawHex(row, false, empty, undefined, false, false, 0, undefined, false);
    row.restore();
  }
  for (let z = 0; z < props.rows; z++) {
    context.drawImage(
      strip,
      (z % 2) * half - margin,
      z * 30 - margin,
      strip.width / sx,
      strip.height / sy,
    );
  }
  if (props.terrain) {
    for (let i = 0; i < props.terrain.samples.length; i++) {
      if (props.terrain.samples[i]) paintCell(overview, i, props.cells.get(hexKey(i, props.cols)));
    }
  }
  // Paving can have coverage even where the terrain atlas has no sample.
  for (const i of props.surroundingPaving?.keys() ?? []) {
    if (!props.terrain?.samples[i]) paintCell(overview, i, props.cells.get(hexKey(i, props.cols)));
  }
  for (const [key, cell] of props.cells) {
    const [x, z] = key.split(",").map(Number);
    const index = z! * props.cols + x!;
    if (props.terrain?.samples[index] || props.surroundingPaving?.has(index)) continue;
    if (
      !cell.tile?.value &&
      !cell.claim?.value &&
      !cell.building?.value &&
      !props.highlighted.has(z! * props.cols + x!)
    )
      continue;
    paintCell(overview, z! * props.cols + x!, cell);
  }
  for (const i of props.highlighted) {
    if (
      !props.terrain?.samples[i] &&
      !props.surroundingPaving?.has(i) &&
      !props.cells.has(hexKey(i, props.cols))
    )
      paintCell(overview, i, undefined);
  }
  for (const i of visited) paintCell(overview, i, props.preview(i));
  refreshDetail(true);
}

// The overview is a bounded bitmap. At close zoom a second, viewport-sized patch
// adds native-resolution detail without allocating a device-pixel canvas for the whole claim.
const detailCanvas = ref<HTMLCanvasElement>();
interface DetailBox {
  left: number;
  top: number;
  right: number;
  bottom: number;
}
const detailBox = shallowRef<DetailBox>();
let detail: Surface | undefined;
let detailFrame = 0;
let detailResolution = 0;
let zooming = false;
let finishZoom: ReturnType<typeof setTimeout>;
// Use displayed hex width, independent of board size or the zoom slider value.
const hexPixels = computed(() => HEX_WIDTH * scale.value);
const detailOpacity = computed(() => Math.max(0, Math.min(1, (hexPixels.value - 14) / 10)));
const labelOpacity = computed(() => Math.max(0, Math.min(1, (hexPixels.value - 29) / 9)));
// Nameplates grow more slowly than their footprints, leaving room for full names.
const plateScale = computed(() => Math.min(1.2, 1.2 / Math.max(1, scale.value)));
function releaseHiddenDetail() {
  if (detailOpacity.value || !detailCanvas.value) return;
  detailBox.value = undefined;
  detail = undefined;
  detailCanvas.value.width = 1;
  detailCanvas.value.height = 1;
}

function drawCell(index: number, cell?: PlanAppearance) {
  if (overview) paintCell(overview, index, cell);
  const box = detailBox.value;
  if (!detail || !box) return;
  const { x, y } = hexCenter(index, props.cols);
  if (x + half >= box.left && x - half <= box.right && y + 20 >= box.top && y - 20 <= box.bottom) {
    paintCell(detail, index, cell);
  }
}

function refreshDetail(force = false) {
  const view = viewport.value,
    base = canvas.value,
    el = detailCanvas.value;
  if (!view || !base || !el || !overview) return;
  if (!detailOpacity.value) {
    // Leave the previous patch in place until the fade-out finishes.
    if (force || (detail && Number(getComputedStyle(el).opacity) === 0)) releaseHiddenDetail();
    return;
  }
  const s = scale.value;
  const rect = base.getBoundingClientRect(),
    clip = view.getBoundingClientRect();
  const left = Math.max(0, (clip.left - rect.left) / s),
    top = Math.max(0, (clip.top - rect.top) / s);
  const right = Math.min(gridWidth.value, (clip.right - rect.left) / s),
    bottom = Math.min(gridHeight.value, (clip.bottom - rect.top) / s);
  if (right <= left || bottom <= top) {
    detailBox.value = undefined;
    return;
  }
  const pad = 128 / s;
  const box = {
    left: Math.max(0, Math.floor(left - pad)),
    top: Math.max(0, Math.floor(top - pad)),
    right: Math.min(gridWidth.value, Math.ceil(right + pad)),
    bottom: Math.min(gridHeight.value, Math.ceil(bottom + pad)),
  };
  const w = box.right - box.left,
    h = box.bottom - box.top;
  // Render slightly ahead of the gesture: nearby zoom steps reuse this same sharp bitmap.
  // One screen pixel is sufficient while scaling. Resolve high-DPI detail after the last input.
  const desired = s * (zooming ? Math.min(1, pixelRatio.value) : pixelRatio.value);
  const bucket = 2 ** (Math.ceil(2 * Math.log2(desired)) / 2);
  const resolution = Math.min(bucket, 4096 / w, 4096 / h);
  const old = detailBox.value;
  if (
    !force &&
    old &&
    left >= old.left &&
    top >= old.top &&
    right <= old.right &&
    bottom <= old.bottom &&
    detailResolution >= Math.min(desired, resolution) * 0.98
  )
    return;
  detailResolution = resolution;
  el.width = Math.max(1, Math.ceil(w * resolution));
  el.height = Math.max(1, Math.ceil(h * resolution));
  const ctx = el.getContext("2d");
  if (!ctx) return;
  const stampScale = Math.max(1, Math.ceil(resolution));
  if (force || detail?.stampScale !== stampScale)
    detail = { ctx, closeUp: true, stampScale, stamps: new Map() };
  const surface = detail!;
  ctx.setTransform(
    el.width / w,
    0,
    0,
    el.height / h,
    (-box.left * el.width) / w,
    (-box.top * el.height) / h,
  );
  detailBox.value = box;
  const firstRow = Math.max(0, Math.floor((box.top - 40) / 30));
  const lastRow = Math.min(props.rows - 1, Math.ceil(box.bottom / 30));
  const firstCol = Math.max(0, Math.floor(box.left / HEX_WIDTH) - 2);
  const lastCol = Math.min(props.cols - 1, Math.ceil(box.right / HEX_WIDTH));
  for (let z = firstRow; z <= lastRow; z++) {
    for (let x = firstCol; x <= lastCol; x++) {
      const index = z * props.cols + x;
      paintCell(
        surface,
        index,
        visited.has(index) ? props.preview(index) : props.cells.get(hexKey(index, props.cols)),
      );
    }
  }
}

function scheduleDetail() {
  if (detailFrame || redrawFrame || (!detailOpacity.value && !detail)) return;
  detailFrame = requestAnimationFrame(() => {
    detailFrame = 0;
    refreshDetail();
  });
}
const detailStyle = computed(() => {
  const box = detailBox.value;
  if (!box) return { width: "0", height: "0" };
  return {
    left: (box.left / gridWidth.value) * 100 + "%",
    top: (box.top / gridHeight.value) * 100 + "%",
    width: ((box.right - box.left) / gridWidth.value) * 100 + "%",
    height: ((box.bottom - box.top) / gridHeight.value) * 100 + "%",
  };
});
const measure = document.createElement("canvas").getContext("2d")!;
measure.font = "600 10px system-ui";
const nameplates = computed(() => {
  const box = detailBox.value;
  if (!box || !labelOpacity.value) return [];
  return buildings.value.labels.flatMap((label) => {
    if (
      label.x + label.width / 2 < box.left ||
      label.x - label.width / 2 > box.right ||
      label.y + 9 < box.top ||
      label.y - 9 > box.bottom
    )
      return [];
    let text = label.name;
    const available = label.width / plateScale.value - 12;
    if (measure.measureText(text).width > available) {
      const words = text.trim().split(/\s+/);
      text =
        words.length === 1
          ? text.slice(0, 2)
          : words
              .slice(0, 3)
              .map((w) => w[0])
              .join("");
      text = text.toUpperCase();
      while (text.length > 1 && measure.measureText(text).width > available)
        text = text.slice(0, -1);
    }
    return [
      {
        ...label,
        text,
        plateWidth: Math.min(available + 8, measure.measureText(text).width + 8),
      },
    ];
  });
});
let redrawFrame = 0;
function scheduleSurface() {
  if (!redrawFrame)
    redrawFrame = requestAnimationFrame(() => {
      redrawFrame = 0;
      resetSurface();
    });
}
watch(
  [
    gridWidth,
    gridHeight,
    pixelRatio,
    () => mode.value,
    () => props.terrainStyle,
    () => props.pavingStyle,
    () => props.terrain,
    () => props.surroundingPaving,
  ],
  scheduleSurface,
  {
    flush: "post",
  },
);
let wheelAnchor: BrushPoint | undefined;
function wheelZoom(event: WheelEvent) {
  if (!event.deltaY || pointer !== undefined || panStart.value) return;
  const view = viewport.value!;
  const unit =
    event.deltaMode === WheelEvent.DOM_DELTA_LINE
      ? 16
      : event.deltaMode === WheelEvent.DOM_DELTA_PAGE
        ? view.clientHeight
        : 1;
  const next = Math.min(
    maxBoardZoom(props.cols, props.rows),
    Math.max(
      minBoardZoom(props.cols, props.rows),
      zoom.value * Math.exp(-event.deltaY * unit * 0.0015),
    ),
  );
  if (next === zoom.value) return;
  const bounds = view.getBoundingClientRect();
  wheelAnchor = { x: event.clientX - bounds.left, y: event.clientY - bounds.top };
  zoom.value = next;
}

// Keep the same point in view as zoom or the available screen space changes.
watch([scale, width, height], async ([nextScale, w, h], [oldScale, oldW, oldH]) => {
  const view = viewport.value;
  const el = canvas.value;
  if (!view || !el || !w || !h) return;
  const anchor = wheelAnchor;
  wheelAnchor = undefined;
  const x = oldW
    ? (view.scrollLeft + (anchor?.x ?? oldW / 2) - el.offsetLeft) / oldScale
    : gridWidth.value / 2;
  const y = oldH
    ? (view.scrollTop + (anchor?.y ?? oldH / 2) - el.offsetTop) / oldScale
    : gridHeight.value / 2;
  await nextTick();
  view.scrollLeft = el.offsetLeft + x * nextScale - (anchor?.x ?? w / 2);
  view.scrollTop = el.offsetTop + y * nextScale - (anchor?.y ?? h / 2);
  zooming = true;
  clearTimeout(finishZoom);
  finishZoom = setTimeout(() => {
    zooming = false;
    scheduleDetail();
  }, 64);
  if (!overview) scheduleSurface();
  else scheduleDetail();
});
watch(
  [() => props.cells, () => props.comparison, buildings] as const,
  ([current, diff, geometry], [previous, oldDiff, oldGeometry]) => {
    if (redrawFrame) return;
    for (const key of previous.keys()) {
      if (current.has(key)) continue;
      const [x, z] = key.split(",").map(Number);
      const index = z! * props.cols + x!;
      drawCell(index, visited.has(index) ? props.preview(index) : undefined);
    }
    for (const [key, after] of current) {
      const before = previous.get(key);
      if (
        geometry.borders.get(key) === oldGeometry.borders.get(key) &&
        before?.tile?.value === after?.tile?.value &&
        before?.claim?.value === after?.claim?.value &&
        before?.building?.value === after?.building?.value &&
        before?.building?.cells?.[0] === after?.building?.cells?.[0] &&
        diff?.get(key)?.status === oldDiff?.get(key)?.status
      )
        continue;
      const [x, z] = key.split(",").map(Number);
      const index = z! * props.cols + x!;
      drawCell(index, visited.has(index) ? props.preview(index) : after);
    }
  },
);
watch(
  () => props.highlighted,
  (current, previous) => {
    if (redrawFrame) return;
    const redraw = (i: number) => drawCell(i, props.cells.get(hexKey(i, props.cols)));
    for (const i of previous) if (!current.has(i)) redraw(i);
    for (const i of current) if (!previous.has(i)) redraw(i);
  },
);
onMounted(scheduleSurface);

const panStart = shallowRef<{ id: number; x: number; y: number; left: number; top: number }>();
function centerOnCell([x, z]: [number, number]) {
  const view = viewport.value,
    el = canvas.value;
  if (!view || !el) return;
  view.scrollLeft =
    el.offsetLeft + (x + 0.5 + (z & 1) / 2) * HEX_WIDTH * scale.value - view.clientWidth / 2;
  view.scrollTop = el.offsetTop + (20 + 30 * z) * scale.value - view.clientHeight / 2;
}
defineExpose({
  focus: () => canvas.value?.focus({ preventScroll: true }),
  centerOnCell,
  isInteracting: () => pointer !== undefined || !!panStart.value,
});
function startPan(event: PointerEvent) {
  if (event.button !== 1 || pointer !== undefined || panStart.value) return;
  event.preventDefault();
  const view = viewport.value!;
  canvas.value?.focus({ preventScroll: true });
  view.setPointerCapture(event.pointerId);
  panStart.value = {
    id: event.pointerId,
    x: event.clientX,
    y: event.clientY,
    left: view.scrollLeft,
    top: view.scrollTop,
  };
}
function endPan(event?: PointerEvent) {
  const start = panStart.value;
  if (!start || (event && event.pointerId !== start.id)) return;
  panStart.value = undefined;
  const view = viewport.value;
  if (view?.hasPointerCapture(start.id)) view.releasePointerCapture(start.id);
}
function movePan(event: PointerEvent) {
  const start = panStart.value;
  if (!start || event.pointerId !== start.id) return;
  if (!(event.buttons & 4)) return endPan(event);
  const view = viewport.value!;
  view.scrollLeft = start.left + start.x - event.clientX;
  view.scrollTop = start.top + start.y - event.clientY;
}

function point(event: PointerEvent, rect: DOMRect): BrushPoint {
  return {
    x: ((event.clientX - rect.left) * gridWidth.value) / rect.width,
    y: ((event.clientY - rect.top) * gridHeight.value) / rect.height,
  };
}
const brushPointer = shallowRef<BrushPoint>();
const bigBrush = computed(() =>
  props.bigHexOrigin && !props.disabled && !props.pan
    ? bigHexAt(brushPointer.value ?? center.value, props.bigHexOrigin)
    : undefined,
);
const enclosedPath = computed(
  () => bigBrush.value && outlines(bigHexCells(bigBrush.value, props.cols, props.rows)),
);
function visit(index: number, point: BrushPoint) {
  const cells = props.bigHexOrigin
    ? bigHexCells(bigHexAt(point, props.bigHexOrigin), props.cols, props.rows)
    : [index];
  for (const cell of cells) {
    if (visited.has(cell)) continue;
    visited.add(cell);
    drawCell(cell, props.preview(cell));
  }
}
watch(
  () => props.bigHexOrigin,
  () => {
    brushPointer.value = undefined;
    if (pointer !== undefined && visited.size) finish(false);
  },
);
let edgeTimer: ReturnType<typeof setTimeout> | undefined;
let scheduledEdge = "";
function clearEdge() {
  clearTimeout(edgeTimer);
  edgeTimer = undefined;
  scheduledEdge = "";
}
watch(() => props.viewingTerrain, clearEdge);
function considerGrowth(index: number, painted = false) {
  if (
    (props.viewingTerrain && !painted) ||
    props.selecting ||
    index < 0 ||
    pointer !== undefined ||
    panStart.value
  ) {
    clearEdge();
    return;
  }
  const x = index % props.cols,
    z = Math.floor(index / props.cols);
  const edge = [
    x < 3 ? "left" : x >= props.cols - 3 ? "right" : "",
    z < 3 ? "top" : z >= props.rows - 3 ? "bottom" : "",
  ].join("");
  if (!edge) {
    clearEdge();
    return;
  }
  if (scheduledEdge === edge) return;
  clearEdge();
  scheduledEdge = edge;
  edgeTimer = setTimeout(() => {
    if (pointer === undefined && !panStart.value) emit("nearEdge", x, z);
  }, 350);
}
watch(
  () => [props.gridX, props.gridZ, props.cols, props.rows] as const,
  async ([left, top, cols], [oldLeft, oldTop, oldCols]) => {
    clearEdge();
    brushPointer.value = undefined;
    if (pointer !== undefined) finish(false);
    const dx = oldLeft - left,
      dz = oldTop - top;
    selected.value =
      (Math.floor(selected.value / oldCols) + dz) * cols + (selected.value % oldCols) + dx;
    const view = viewport.value,
      el = canvas.value;
    if (!view || !el) return;
    const sx = view.scrollLeft - el.offsetLeft + dx * HEX_WIDTH * scale.value;
    const sy = view.scrollTop - el.offsetTop + dz * 30 * scale.value;
    await nextTick();
    view.scrollLeft = el.offsetLeft + sx;
    view.scrollTop = el.offsetTop + sy;
  },
);
function start(event: PointerEvent) {
  if (
    !event.isPrimary ||
    event.button !== 0 ||
    panStart.value ||
    props.pan ||
    (props.disabled && !props.selecting) ||
    pointer !== undefined
  )
    return;
  const el = canvas.value!;
  const p = point(event, el.getBoundingClientRect());
  const index = hexAt(p.x, p.y, props.cols, props.rows);
  if (index < 0) return;
  clearEdge();
  event.preventDefault();
  el.focus({ preventScroll: true });
  el.setPointerCapture(event.pointerId);
  pointer = event.pointerId;
  lastPoint = p;
  selected.value = index;
  if (props.moveSource) {
    moveGrab.value = props.moveSource.occupied.has(index) ? index : props.moveSource.anchor;
    return;
  }
  if (props.selecting) {
    selectionStart.value = index;
    extendSelection = event.shiftKey || event.ctrlKey || event.metaKey;
    dragCandidate =
      !extendSelection && props.dragSource?.occupied.has(index) ? props.dragSource : undefined;
    return;
  }
  if (props.bigHexOrigin) brushPointer.value = p;
  emit("start");
  visit(index, p);
}
function move(event: PointerEvent) {
  if (!event.isPrimary || (pointer !== undefined && event.pointerId !== pointer)) return;
  const rect = canvas.value!.getBoundingClientRect();
  const end = point(event, rect);
  const index = hexAt(end.x, end.y, props.cols, props.rows);
  if (index >= 0) {
    brushPointer.value = props.bigHexOrigin ? end : undefined;
    selected.value = index;
    if (dragCandidate && selectionStart.value !== index) draggingSelection.value = dragCandidate;
  }
  if (pointer === undefined) considerGrowth(index);
  if (
    pointer === undefined ||
    props.moveSource ||
    selectionStart.value !== undefined ||
    !props.drag
  )
    return;
  const samples = event.getCoalescedEvents?.() ?? [];
  for (const sample of [...samples, event]) {
    const p = point(sample, rect);
    traceBrush(lastPoint ?? p, p, visit, props.cols, props.rows);
    lastPoint = p;
  }
}
function finish(commit: boolean) {
  if (pointer === undefined) return;
  const id = pointer;
  pointer = undefined;
  lastPoint = undefined;
  const indices = [...visited];
  visited.clear();
  if (canvas.value?.hasPointerCapture(id)) canvas.value.releasePointerCapture(id);
  if (moveGrab.value !== undefined) {
    const from = moveGrab.value;
    moveGrab.value = undefined;
    if (commit && props.moveSource?.anchor !== undefined)
      emit(
        "moveSelection",
        from === selected.value ? props.moveSource.anchor : from,
        selected.value,
      );
    return;
  }
  if (selectionStart.value !== undefined) {
    const from = selectionStart.value;
    const dragged = draggingSelection.value;
    selectionStart.value = undefined;
    draggingSelection.value = dragCandidate = undefined;
    if (dragged) {
      if (commit && dragged === props.dragSource && from !== selected.value)
        emit("moveSelection", from, selected.value);
      return;
    }
    if (commit && props.selecting)
      emit("pick", boxIndices(from, selected.value, props.cols), extendSelection);
    return;
  }
  if (commit && !props.disabled && !props.selecting) {
    emit("stroke", indices);
    considerGrowth(selected.value, true);
  }
  // Replace the preview with the optimistic result (or restore on cancellation).
  void nextTick(() => {
    for (const index of indices) drawCell(index, props.cells.get(hexKey(index, props.cols)));
  });
}
function end(event: PointerEvent) {
  if (event.pointerId !== pointer) return;
  move(event);
  const pt = point(event, canvas.value!.getBoundingClientRect());
  finish(
    (!props.moveSource && !draggingSelection.value) ||
      hexAt(pt.x, pt.y, props.cols, props.rows) >= 0,
  );
}
function keys(event: KeyboardEvent) {
  if (
    pointer !== undefined &&
    (event.ctrlKey || event.metaKey) &&
    event.key.toLowerCase() === "z"
  ) {
    event.preventDefault();
    finish(false);
    return;
  }
  if (event.ctrlKey || event.metaKey || event.altKey) return;
  if (event.key === "Escape") {
    if (props.moveSource) emit("cancelMove");
    else if (props.selecting && pointer === undefined) emit("clearSelection");
    finish(false);
    return;
  }
  if (event.key === "Enter" || event.key === " ") {
    event.preventDefault();
    if (pointer !== undefined) return;
    if (props.moveSource?.anchor !== undefined)
      emit("moveSelection", props.moveSource.anchor, selected.value);
    else if (props.selecting) emit("pick", [selected.value], event.shiftKey);
    else if (!props.disabled) {
      emit("start");
      emit(
        "stroke",
        bigBrush.value ? bigHexCells(bigBrush.value, props.cols, props.rows) : [selected.value],
      );
      if (props.viewingTerrain) considerGrowth(selected.value, true);
    }
    return;
  }
  const keys: Record<string, [number, number]> = {
    ArrowLeft: [-1, 0],
    ArrowRight: [1, 0],
    ArrowUp: [0, -1],
    ArrowDown: [0, 1],
  };
  const offset = keys[event.key];
  if (!offset) return;
  brushPointer.value = undefined;
  event.preventDefault();
  selected.value =
    Math.max(0, Math.min(props.rows - 1, Math.floor(selected.value / props.cols) + offset[1])) *
      props.cols +
    Math.max(0, Math.min(props.cols - 1, (selected.value % props.cols) + offset[0]));
  considerGrowth(selected.value);
  const view = viewport.value!;
  const { x, y } = center.value;
  const el = canvas.value!;
  const px = el.offsetLeft + x * scale.value;
  const py = el.offsetTop + y * scale.value;
  const pad = 20 * scale.value;
  view.scrollLeft = Math.min(px - pad, Math.max(view.scrollLeft, px + pad - view.clientWidth));
  view.scrollTop = Math.min(py - pad, Math.max(view.scrollTop, py + pad - view.clientHeight));
}
watch(
  () => props.disabled,
  (disabled) => {
    if (disabled) finish(false);
  },
);
watch([() => props.selecting, () => props.pan], () => {
  clearEdge();
  finish(false);
});
onMounted(() => window.addEventListener("blur", cancelPan));
function cancelPan() {
  finish(false);
  endPan();
}
onBeforeUnmount(() => {
  window.removeEventListener("blur", cancelPan);
  endPan();
  clearEdge();
  clearTimeout(finishZoom);
  cancelAnimationFrame(redrawFrame);
  pointer = undefined;
  cancelAnimationFrame(detailFrame);
  overview = undefined;
  detail = undefined;
});
</script>

<template>
  <div class="absolute inset-0">
    <div
      ref="viewport"
      class="absolute inset-0 overflow-auto overscroll-contain"
      :class="{ 'cursor-grabbing': panStart }"
      @scroll.passive="scheduleDetail"
      @wheel.prevent="wheelZoom"
      @pointerdown="startPan"
      @pointermove="movePan"
      @pointerup="endPan"
      @pointercancel="endPan"
      @lostpointercapture="endPan"
      @auxclick.middle.prevent
    >
      <!-- Allow edge hexes to pan to the center even when zoomed out. -->
      <div
        class="relative grid h-max min-h-full w-max min-w-full place-items-center"
        :style="{
          padding: `${height / 2 + margin * 30 * scale}px ${width / 2 + margin * HEX_WIDTH * scale}px`,
        }"
      >
        <ClaimPlannerWorldMargin
          v-if="surroundings"
          :data="surroundings"
          :cols="cols"
          :rows="rows"
          :fills="terrainStyle.fills"
          :paving-fill="pavingStyle.fill"
          :scale="scale"
        />
        <canvas
          ref="canvas"
          class="relative block select-none"
          :style="{ width: gridWidth * scale + 'px', height: gridHeight * scale + 'px' }"
          :class="[
            pan ? 'touch-auto' : 'touch-none',
            panStart || draggingSelection
              ? 'cursor-grabbing'
              : moveSource
                ? 'cursor-move'
                : !pan && 'cursor-crosshair',
          ]"
          tabindex="0"
          role="application"
          :aria-label="`Claim grid. ${info}. Arrow keys to move, Enter to ${moveSource ? 'move selection, Escape to cancel' : selecting ? 'select, Shift+Enter to extend, Escape to clear' : 'place, Escape for Select mode'}.`"
          @pointerdown="start"
          @pointermove="move"
          @pointerleave="clearEdge"
          @pointerup="end"
          @pointercancel="
            (e) => {
              if (e.pointerId === pointer) finish(false);
            }
          "
          @lostpointercapture="
            (e) => {
              if (e.pointerId === pointer) finish(false);
            }
          "
          @keydown="keys"
        />
        <div
          aria-hidden="true"
          class="pointer-events-none absolute overflow-hidden"
          :style="{ width: gridWidth * scale + 'px', height: gridHeight * scale + 'px' }"
        >
          <canvas
            ref="detailCanvas"
            class="absolute transition-opacity duration-100 motion-reduce:transition-none"
            :style="[detailStyle, { opacity: detailBox ? detailOpacity : 0 }]"
            @transitionend.self="releaseHiddenDetail"
          />
        </div>
        <svg
          class="pointer-events-none absolute"
          :style="{ width: gridWidth * scale + 'px', height: gridHeight * scale + 'px' }"
          aria-hidden="true"
          :viewBox="`0 0 ${gridWidth} ${gridHeight}`"
        >
          <g
            class="transition-opacity duration-100 motion-reduce:transition-none"
            :style="{ opacity: detailBox ? labelOpacity : 0 }"
            font-family="system-ui,sans-serif"
            font-weight="600"
            font-size="10"
            text-anchor="middle"
          >
            <g
              v-for="plate in nameplates"
              :key="plate.x + ',' + plate.y"
              :transform="`translate(${plate.x} ${plate.y}) scale(${plateScale})`"
            >
              <rect
                :x="-plate.plateWidth / 2"
                y="-7.5"
                :width="plate.plateWidth"
                height="15"
                rx="4"
                fill="#30291f"
                fill-opacity=".92"
                stroke="#f4d296"
                stroke-width=".8"
              />
              <text y="3.5" fill="#fff5df">{{ plate.text }}</text>
            </g>
          </g>
          <rect
            v-if="marquee"
            v-bind="marquee"
            fill="#38bdf8"
            fill-opacity=".16"
            stroke="#0284c7"
            stroke-width="1.5"
            vector-effect="non-scaling-stroke"
          />
          <path
            v-if="movePaths?.perimeter"
            :d="movePaths.perimeter"
            :transform="moveTransform"
            vector-effect="non-scaling-stroke"
            fill-rule="evenodd"
            fill="#f59e0b"
            fill-opacity=".25"
            stroke="#b45309"
            stroke-dasharray="3 2"
          />
          <path
            v-if="movePaths"
            :d="movePaths.footprint"
            fill-rule="evenodd"
            vector-effect="non-scaling-stroke"
            :transform="moveTransform"
            fill="#38bdf8"
            fill-opacity=".4"
            stroke="#075985"
          />
          <path
            v-if="perimeterPath"
            :d="perimeterPath"
            fill="none"
            stroke="currentColor"
            stroke-dasharray="3 2"
          />
          <path
            v-if="ghostPath"
            :d="ghostPath"
            :fill="ghost?.error ? '#ef4444' : '#eab308'"
            fill-opacity=".4"
            stroke="currentColor"
          />
          <path v-if="enclosedPath" :d="enclosedPath" fill="var(--ui-primary)" fill-opacity=".15" />
          <path
            vector-effect="non-scaling-stroke"
            :d="outline"
            :transform="
              bigBrush
                ? `translate(${bigBrush.x} ${bigBrush.y}) scale(3)`
                : `translate(${center.x} ${center.y}) scale(0.94)`
            "
            fill="none"
            stroke="var(--ui-primary)"
            :stroke-width="Math.min(2, Math.max(0.7, hexPixels / 12))"
          />
        </svg>
      </div>
    </div>
    <p
      class="pointer-events-none absolute right-3 bottom-3 max-w-[46%] truncate rounded-lg border border-default bg-default/95 px-2.5 py-1.5 text-xs text-muted shadow-sm"
    >
      {{ info }}
    </p>
  </div>
</template>
