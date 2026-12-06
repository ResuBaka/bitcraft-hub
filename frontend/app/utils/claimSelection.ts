import { hexKey, type PlanCell, type PlanChange } from "./claimPlanner";
import type { PlanGrid } from "./claimLayers";

export function emptySelection() {
  return { tiles: new Set<string>(), buildings: new Set<string>() };
}
type Selection = ReturnType<typeof emptySelection>;
type BoardCells = ReadonlyMap<string, PlanCell>;

export function buildingKey(b: PlanChange, grid: PlanGrid) {
  // A local placement keeps its request ID when its optimistic revision is confirmed.
  // Live snapshots have no revisions; identify their buildings by world anchor and type.
  return b.revision === 0
    ? `live:${b.x + grid.grid_x},${b.z + grid.grid_z}:${b.building_id}`
    : `plan:${b.request_id ?? b.revision}`;
}

// Use doubled horizontal coordinates so a box includes exactly the hex centers
// between its corners, even where alternate rows are shifted half a hex.
export function boxIndices(first: number, last: number, cols: number) {
  if (first === last) return [first];
  const firstRow = Math.floor(first / cols);
  const lastRow = Math.floor(last / cols);
  const fromX = 2 * (first % cols) + (firstRow & 1);
  const toX = 2 * (last % cols) + (lastRow & 1);
  const indices: number[] = [];
  for (let z = Math.min(firstRow, lastRow); z <= Math.max(firstRow, lastRow); z++) {
    const left = Math.ceil((Math.min(fromX, toX) - (z & 1)) / 2);
    const right = Math.floor((Math.max(fromX, toX) - (z & 1)) / 2);
    for (let col = left; col <= right; col++) indices.push(z * cols + col);
  }
  return indices;
}

export function pickSelection(
  previous: Selection,
  cells: BoardCells,
  grid: PlanGrid,
  indices: number[],
  extend: boolean,
  tilesOnly: boolean,
) {
  const result = extend
    ? { tiles: new Set(previous.tiles), buildings: new Set(previous.buildings) }
    : emptySelection();
  for (const index of indices) {
    const building = tilesOnly ? undefined : cells.get(hexKey(index, grid.cols))?.building;
    const set = building?.value ? result.buildings : result.tiles;
    const key = building?.value
      ? buildingKey(building, grid)
      : `${grid.grid_x + (index % grid.cols)},${grid.grid_z + Math.floor(index / grid.cols)}`;
    // Extended clicks toggle; extended boxes add, even if they cross a building twice.
    if (extend && indices.length === 1 && set.has(key)) set.delete(key);
    else set.add(key);
  }
  return result;
}

export function inspectSelection(selection: Selection, cells: BoardCells, grid: PlanGrid) {
  const indices = new Set<number>();
  const buildings = new Map<string, PlanChange>();
  for (const key of selection.tiles) {
    const [x, z] = key.split(",").map(Number);
    indices.add((z! - grid.grid_z) * grid.cols + x! - grid.grid_x);
  }
  const firstTile = indices.values().next().value;
  if (selection.buildings.size) {
    // Resolve against visible owners, not the active editing layer: one building
    // can be partly covered by another or disappear on the next live refresh.
    const keys = new Map<PlanChange, string>();
    for (const [pos, cell] of cells) {
      const b = cell.building;
      if (!b?.value) continue;
      let key = keys.get(b);
      if (key === undefined) {
        key = buildingKey(b, grid);
        keys.set(b, key);
      }
      if (!selection.buildings.has(key)) continue;
      buildings.set(key, b);
      const [x, z] = pos.split(",").map(Number);
      indices.add(z! * grid.cols + x!);
    }
  }
  return { indices, buildings, firstTile };
}

// Only selected plan contents move; the atlas and live claim are references.
// A tile pick includes the visible paving and claim fields, each on its own layer.
export function movableSelection(
  selection: Selection,
  buildings: ReadonlyMap<string, PlanChange>,
  cells: BoardCells,
  grid: PlanGrid,
) {
  const sources = new Map<number, { revision: number; cells?: number[] }>();
  const occupied = new Set<number>();
  const perimeter = new Set<number>();
  for (const tile of selection.tiles) {
    const [x, z] = tile.split(",").map(Number);
    const col = x! - grid.grid_x,
      row = z! - grid.grid_z;
    const cell = cells.get(`${col},${row}`);
    const index = row * grid.cols + col;
    for (const field of [cell?.tile, cell?.claim]) {
      if (!field?.value || field.revision <= 0) continue;
      let source = sources.get(field.revision);
      if (!source) sources.set(field.revision, (source = { revision: field.revision, cells: [] }));
      source.cells!.push(index);
      occupied.add(index);
    }
  }
  for (const b of buildings.values()) {
    if (b.revision <= 0) continue;
    sources.set(b.revision, { revision: b.revision });
    for (const i of b.cells ?? [b.z * grid.cols + b.x]) occupied.add(i);
    for (const i of b.perimeter ?? []) perimeter.add(i);
  }
  return {
    items: [...sources.values()],
    occupied,
    perimeter,
    anchor: occupied.values().next().value,
  };
}

// Trace the exterior and holes once when grabbing the selection. Integer vertex
// coordinates avoid rounding gaps; a dense region needs only its boundary in SVG.
export function selectionPath(occupied: ReadonlySet<number>, cols: number) {
  const stride = 2 * cols + 2;
  const edges = new Map<number, number>();
  for (const index of occupied) {
    const x = index % cols,
      z = Math.floor(index / cols),
      odd = z & 1;
    const top = 3 * z * stride + 2 * x + 1 + odd;
    const right = top + stride + 1,
      left = right - 2,
      bottom = top + 4 * stride;
    const east = x + 1 < cols,
      west = x > 0;
    const rightDiag = x + odd < cols,
      leftDiag = x + odd > 0;
    if (!rightDiag || !occupied.has(index - cols + odd)) edges.set(top, right);
    if (!east || !occupied.has(index + 1)) edges.set(right, right + 2 * stride);
    if (!rightDiag || !occupied.has(index + cols + odd)) edges.set(right + 2 * stride, bottom);
    if (!leftDiag || !occupied.has(index + cols + odd - 1)) edges.set(bottom, left + 2 * stride);
    if (!west || !occupied.has(index - 1)) edges.set(left + 2 * stride, left);
    if (!leftDiag || !occupied.has(index - cols + odd - 1)) edges.set(left, top);
  }
  const rings: string[] = [];
  for (const start of edges.keys()) {
    let v = start;
    const points = [];
    do {
      points.push(`${v % stride},${Math.floor(v / stride)}`);
      const next = edges.get(v)!;
      edges.delete(v);
      v = next;
    } while (v !== start);
    rings.push("M" + points.join(" ") + "Z");
  }
  return rings.join("");
}

export interface SelectionMove {
  type: "move";
  from: number;
  to: number;
  items: { revision: number; cells?: number[] }[];
}
