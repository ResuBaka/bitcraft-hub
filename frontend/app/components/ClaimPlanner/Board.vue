<script setup lang="ts">
import { buildingGeometry } from "~/utils/claimBuildingOutline";
import type { ComparisonCell } from "~/utils/claimLayers";
import { useElementSize } from "@vueuse/core";
import { hexKey, type PlanCell, type PlanAppearance } from "~/utils/claimPlanner";
import {
  boardHeight,
  boardWidth,
  HEX_WIDTH,
  maxBoardZoom,
  minBoardZoom,
  hexAt,
  hexCenter,
  traceBrush,
  type BrushPoint,
} from "~/utils/claimBrush";
import { PAVING_TEXTURE_COLORS } from "~/utils/pavingColors";
import { PAVING_TILE_DETAILS } from "~/utils/pavingPreviewCatalog";

const props = defineProps<{
  cells: Map<string, PlanCell>;
  gridX: number;
  gridZ: number;
  comparison?: Map<string, ComparisonCell>;
  cols: number;
  rows: number;
  buildingPreview?: (index: number) => { cells: number[]; perimeter: number[]; error?: string };
  preview: (index: number) => PlanAppearance;
  disabled: boolean;
  drag: boolean;
  pan: boolean;
}>();
const zoom = defineModel<number>("zoom", { required: true });
const emit = defineEmits<{
  start: [];
  stroke: [indices: number[]];
  nearEdge: [x: number, z: number];
}>();
const palette = usePavingPalette();
const mode = useColorMode();
const canvas = ref<HTMLCanvasElement>();
const viewport = ref<HTMLDivElement>();
const { width, height } = useElementSize(viewport);
const gridWidth = computed(() => boardWidth(props.cols));
const gridHeight = computed(() => boardHeight(props.rows));
// Keep the initial fit when rows are added: a stationary pointer stays over the same world hex.
const initialCols = props.cols,
  initialRows = props.rows;
const scale = computed(() => {
  const w = width.value / boardWidth(initialCols),
    h = height.value / boardHeight(initialRows);
  const fit =
    initialCols > 32 || initialRows > 32 ? Math.max(0.01, Math.min(w, h)) : Math.max(0.65, w, h);
  return zoom.value * fit;
});
const selected = ref(Math.floor(props.rows / 2) * props.cols + Math.floor((props.cols - 1) / 2));
const center = computed(() => hexCenter(selected.value, props.cols));
const info = computed(() => {
  const cell = props.cells.get(hexKey(selected.value, props.cols));
  const paving = cell?.tile?.value;
  const comparison = props.comparison?.get(hexKey(selected.value, props.cols));
  return [
    `Hex (${selected.value % props.cols}, ${Math.floor(selected.value / props.cols)})`,
    paving && (PAVING_TILE_DETAILS.get(Number(paving))?.name ?? "Paving"),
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
const outline = `M0,-20 L${half},-10 V10 L0,20 L${-half},10 V-10 Z`;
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
const visited = new Set<number>();

// A hex's background, paving, claim border, and footprint are shared by many cells.
// Rasterize each visual combination once per theme/palette/resolution.
function hexStamp(
  { stampScale, stamps }: Surface,
  border: number,
  tile: string | null | undefined,
  claimed: boolean,
  building: boolean,
  diff: ComparisonCell["status"],
) {
  const color = tile
    ? (palette.value[Number(tile)] ?? PAVING_TEXTURE_COLORS[Number(tile)] ?? "#887c68")
    : empty;
  const key = [color, claimed, building, diff, border].join("|");
  const cached = stamps.get(key);
  if (cached) return cached;
  const image = document.createElement("canvas");
  image.width = Math.ceil((HEX_WIDTH + 2) * stampScale);
  image.height = Math.ceil(42 * stampScale);
  const ctx = image.getContext("2d")!;
  ctx.setTransform(stampScale, 0, 0, stampScale, image.width / 2, image.height / 2);
  ctx.fillStyle = color;
  ctx.fill(hex);
  ctx.strokeStyle = edge;
  ctx.stroke(hex);
  if (claimed) {
    ctx.save();
    ctx.scale(0.89, 0.89);
    ctx.strokeStyle = mode.value === "dark" ? "rgba(91,210,212,.72)" : "rgba(8,145,163,.70)";
    ctx.lineWidth = building ? 0.85 : 1.45;
    ctx.stroke(hex);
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
    ctx.scale(0.76, 0.76);
    ctx.strokeStyle = {
      match: "#22c55e",
      planned: "#f59e0b",
      live: "#38bdf8",
      different: "#ef4444",
    }[diff];
    ctx.lineWidth = 4;
    ctx.stroke(hex);
  }
  // Bound retained sprite pixels even if an editor cycles through many palette combinations.
  const limit = Math.floor((8 * 1024 * 1024) / (4 * image.width * image.height));
  if (stamps.size >= limit) stamps.delete(stamps.keys().next().value!);
  stamps.set(key, image);
  return image;
}

function paintCell(
  surface: Surface,
  index: number,
  cell: PlanAppearance | undefined,
  marker: boolean,
) {
  const { ctx: context, stampScale } = surface;
  const key = hexKey(index, props.cols);
  const { x, y } = hexCenter(index, props.cols);
  const building = cell?.building?.value;
  const diff = props.comparison?.get(key)?.status;
  const border = building
    ? (buildings.value.borders.get(key) ?? (cell?.building?.cells ? 0 : 63))
    : 0;
  const stamp = hexStamp(
    surface,
    border,
    cell?.tile?.value,
    !!cell?.claim?.value,
    !!building,
    diff,
  );
  const w = stamp.width / stampScale,
    h = stamp.height / stampScale;
  context.drawImage(stamp, x - w / 2, y - h / 2, w, h);
  if (marker && building && (!cell?.building?.cells?.length || cell.building.cells[0] === index)) {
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
    context.fillStyle = "white";
    context.textAlign = "center";
    context.font = "bold 9px sans-serif";
    context.fillText(building.slice(0, 2).toUpperCase(), 0, 6);
    context.restore();
  }
}

function resetSurface() {
  const el = canvas.value;
  if (!el || !width.value || !height.value) return;
  // The overview only needs to be sharp up to the start of close-up detail.
  const resolution = Math.min(
    Math.max(1, window.devicePixelRatio),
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
  overview = { ctx: context, stampScale: Math.max(1, resolution), stamps: new Map() };

  // Every empty row is identical apart from its odd-row offset. Blit one row
  // instead of visiting the board's entire bounding rectangle.
  const strip = document.createElement("canvas");
  const margin = 1;
  strip.width = Math.ceil((props.cols * HEX_WIDTH + 2 * margin) * sx);
  strip.height = Math.ceil((40 + 2 * margin) * sy);
  const row = strip.getContext("2d")!;
  row.setTransform(sx, 0, 0, sy, margin * sx, margin * sy);
  row.fillStyle = empty;
  row.strokeStyle = edge;
  for (let col = 0; col < props.cols; col++) {
    row.save();
    row.translate((col + 0.5) * HEX_WIDTH, 20);
    row.fill(hex);
    row.stroke(hex);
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
  for (const [key, cell] of props.cells) {
    if (!cell.tile?.value && !cell.claim?.value && !cell.building?.value) continue;
    const [x, z] = key.split(",").map(Number);
    paintCell(overview, z! * props.cols + x!, cell, true);
  }
  for (const i of visited) paintCell(overview, i, props.preview(i), true);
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
// Start sharpening before the overview markers give way to readable nameplates.
const detailOpacity = computed(() => Math.max(0, Math.min(1, (scale.value - 0.65) / 0.25)));
function releaseHiddenDetail() {
  if (detailOpacity.value || !detailCanvas.value) return;
  detailBox.value = undefined;
  detail = undefined;
  detailCanvas.value.width = 1;
  detailCanvas.value.height = 1;
}

function drawCell(index: number, cell?: PlanAppearance) {
  if (overview) paintCell(overview, index, cell, true);
  const box = detailBox.value;
  if (!detail || !box) return;
  const { x, y } = hexCenter(index, props.cols);
  if (x + half >= box.left && x - half <= box.right && y + 20 >= box.top && y - 20 <= box.bottom) {
    paintCell(detail, index, cell, false);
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
  const desired = s * (zooming ? Math.min(1, window.devicePixelRatio) : window.devicePixelRatio);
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
  const stampScale = Math.min(4, Math.max(1, Math.ceil(resolution)));
  if (force || detail?.stampScale !== stampScale) detail = { ctx, stampScale, stamps: new Map() };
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
        false,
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
  if (!box) return [];
  return buildings.value.labels.flatMap((label) => {
    if (
      label.x + label.width / 2 < box.left ||
      label.x - label.width / 2 > box.right ||
      label.y + 9 < box.top ||
      label.y - 9 > box.bottom
    )
      return [];
    let text = label.name;
    const available = label.width - 12;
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
        plateWidth: Math.min(label.width - 4, measure.measureText(text).width + 8),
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
watch([gridWidth, gridHeight, () => mode.value, palette], scheduleSurface, { flush: "post" });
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
onMounted(scheduleSurface);

const panStart = shallowRef<{ id: number; x: number; y: number; left: number; top: number }>();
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
function visit(index: number) {
  if (visited.has(index)) return;
  visited.add(index);
  drawCell(index, props.preview(index));
}
let edgeTimer: ReturnType<typeof setTimeout> | undefined;
let scheduledEdge = "";
function clearEdge() {
  clearTimeout(edgeTimer);
  edgeTimer = undefined;
  scheduledEdge = "";
}
function considerGrowth(index: number) {
  if (index < 0 || pointer !== undefined || panStart.value) {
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
    props.disabled ||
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
  emit("start");
  visit(index);
}
function move(event: PointerEvent) {
  if (!event.isPrimary || (pointer !== undefined && event.pointerId !== pointer)) return;
  const rect = canvas.value!.getBoundingClientRect();
  const end = point(event, rect);
  const index = hexAt(end.x, end.y, props.cols, props.rows);
  if (index >= 0) selected.value = index;
  if (pointer === undefined) considerGrowth(index);
  if (pointer === undefined || !props.drag) return;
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
  if (commit && !props.disabled) {
    emit("stroke", indices);
    considerGrowth(selected.value);
  }
  // Replace the preview with the optimistic result (or restore on cancellation).
  void nextTick(() => {
    for (const index of indices) drawCell(index, props.cells.get(hexKey(index, props.cols)));
  });
}
function end(event: PointerEvent) {
  if (event.pointerId !== pointer) return;
  move(event);
  finish(true);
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
    finish(false);
    return;
  }
  if (event.key === "Enter" || event.key === " ") {
    event.preventDefault();
    if (!props.disabled && pointer === undefined) {
      emit("start");
      emit("stroke", [selected.value]);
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
onMounted(() => window.addEventListener("blur", cancelPan));
function cancelPan() {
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
        :style="{ padding: `${height / 2}px ${width / 2}px` }"
      >
        <canvas
          ref="canvas"
          class="block select-none"
          :style="{ width: gridWidth * scale + 'px', height: gridHeight * scale + 'px' }"
          :class="[
            pan ? 'touch-auto' : 'touch-none',
            panStart ? 'cursor-grabbing' : !pan && 'cursor-crosshair',
          ]"
          tabindex="0"
          role="application"
          :aria-label="`Claim grid. ${info}. Arrow keys to move, Enter to place.`"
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
            :style="{ opacity: detailBox ? detailOpacity : 0 }"
            font-family="system-ui,sans-serif"
            font-weight="600"
            font-size="10"
            text-anchor="middle"
          >
            <g
              v-for="plate in nameplates"
              :key="plate.x + ',' + plate.y"
              :transform="`translate(${plate.x} ${plate.y})`"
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
          <path
            :d="outline"
            :transform="`translate(${center.x} ${center.y}) scale(0.94)`"
            fill="none"
            stroke="var(--ui-primary)"
            stroke-width="2"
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
