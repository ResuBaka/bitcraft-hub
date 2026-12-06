import {
  PLAN_FIELDS,
  type PlanField,
  hexKey,
  type PlanChange,
  type PlanCell,
} from "./claimPlanner";

export interface PlanGrid {
  grid_x: number;
  grid_z: number;
  cols: number;
  rows: number;
  grid_version: number;
}
export interface LiveLayer {
  layer: number;
  claim: string;
}
export interface ClaimSnapshot {
  left: number;
  top: number;
  cols: number;
  rows: number;
  claimed: number[];
  paving: Record<string, number[]>;
  buildings: { id: number; name: string; direction: number; anchor: number; cells: number[] }[];
}

export function translateChange(change: PlanChange, from: PlanGrid, to: PlanGrid): PlanChange {
  if (change.kind === "layer" || change.kind === "delete_layer") return change;
  const dx = from.grid_x - to.grid_x,
    dz = from.grid_z - to.grid_z;
  const index = (i: number) => (Math.floor(i / from.cols) + dz) * to.cols + (i % from.cols) + dx;
  return {
    ...change,
    x: change.x + dx,
    z: change.z + dz,
    cells: change.cells?.map(index),
    perimeter: change.perimeter?.map(index),
  };
}

type Difference = "match" | "planned" | "live" | "different";
export interface ComparisonCell {
  status?: Difference;
  actual?: string;
}

// Use anchor, catalog ID, rotation and the complete footprint, so a partially overlapping
// building (or a symmetric building facing the wrong way) never appears complete.
function signature(id: number | string, direction: number, x: number, z: number, cells: number[]) {
  return [id, Math.floor(direction / 2) % 6, x, z, [...cells].sort((a, b) => a - b).join(",")].join(
    ":",
  );
}

export function projectLiveClaim(
  snapshot: ClaimSnapshot,
  grid: PlanGrid,
  fields: readonly PlanField[] = PLAN_FIELDS,
) {
  const cells = new Map<string, PlanCell>();
  const marks = new Map<string, ComparisonCell>();
  const dx = snapshot.left - grid.grid_x,
    dz = snapshot.top - grid.grid_z;
  const index = (i: number) =>
    (Math.floor(i / snapshot.cols) + dz) * grid.cols + (i % snapshot.cols) + dx;
  const key = (i: number) => hexKey(i, grid.cols);
  function put(i: number, c: PlanChange) {
    const k = key(i);
    let cell = cells.get(k);
    if (!cell) cells.set(k, (cell = {}));
    if (c.kind !== "layer") cell[c.kind] = c;
  }
  const base = {
    author: "Live claim",
    created_at: "",
    layer: 0,
    revision: 0,
    x: 0,
    z: 0,
    reverts: null,
  };
  const claim: PlanChange = { ...base, kind: "claim", value: "claimed" };
  if (fields.includes("claim")) for (const i of snapshot.claimed) put(index(i), claim);
  if (fields.includes("tile"))
    for (const [value, indices] of Object.entries(snapshot.paving)) {
      const paving: PlanChange = { ...base, kind: "tile", value };
      for (const i of indices) put(index(i), paving);
    }
  const buildings = new Set<string>();
  if (!fields.includes("building")) return { cells, marks, buildings, cols: grid.cols };
  for (const b of snapshot.buildings) {
    const anchor = index(b.anchor),
      x = anchor % grid.cols,
      z = Math.floor(anchor / grid.cols),
      occupied = b.cells.map(index);
    const sig = signature(b.id, b.direction, x, z, occupied);
    const building: PlanChange = {
      ...base,
      kind: "building",
      value: b.name,
      x,
      z,
      direction: b.direction,
      building_id: b.id,
      cells: occupied,
    };
    buildings.add(sig);
    for (const i of occupied) {
      const k = key(i);
      marks.set(k, { status: "live", actual: b.name });
      put(i, building);
    }
  }
  return { cells, marks, buildings, cols: grid.cols };
}

export function compareClaim(
  live: ReturnType<typeof projectLiveClaim>,
  planned: Map<string, PlanCell>,
  compareBuildings = true,
) {
  const marks = new Map(compareBuildings ? live.marks : undefined);
  const cells = new Map(live.cells);
  const matches = new Map<PlanChange, boolean>();
  for (const [k, cell] of planned) {
    const base = live.cells.get(k);
    cells.set(k, base ? { ...base, ...cell } : cell);
    const b = cell.building;
    if (!compareBuildings || !b?.value) continue;
    let match = matches.get(b);
    if (match === undefined) {
      const sig = signature(
        b.building_id ?? "marker:" + b.value,
        b.direction ?? 0,
        b.x,
        b.z,
        b.cells ?? [b.z * live.cols + b.x],
      );
      match = live.buildings.has(sig);
      matches.set(b, match);
    }
    const actual = live.marks.get(k);
    marks.set(k, {
      status: match ? "match" : actual ? "different" : "planned",
      actual: actual?.actual,
    });
  }
  return { cells, marks };
}
