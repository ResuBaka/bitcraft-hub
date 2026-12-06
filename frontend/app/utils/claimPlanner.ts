export interface CreatedPlan {
  id: string;
  edit_code: string;
}
export function editCodeKey(id: string) {
  return "claim-planner:edit-code:" + id;
}

export const PLAN_FIELDS = ["tile", "building", "claim"] as const;
export type PlanField = (typeof PLAN_FIELDS)[number];

export interface PlanChange {
  move_group?: number | null;
  perimeter?: number[] | null;
  building_id?: number | null;
  direction?: number | null;
  request_id?: string;
  editor?: string | null;
  redo?: boolean;
  cells?: number[] | null;
  revision: number;
  author: string;
  created_at: string;
  layer: number;
  x: number;
  z: number;
  kind: PlanField | "layer" | "delete_layer";
  value: string | null;
  reverts: number | null;
}

export type PlanAction =
  | { type: "delete_layer"; layer: number }
  | { type: "layer"; name: string }
  | { type: "revert" | "redo"; revision: number }
  | {
      type: "brush";
      building?: { id: number; x: number; z: number; direction: number; perimeter: number[] };
      layer: number;
      cells: { index: number; expected: number }[];
      field: PlanField;
      value: string | null;
    };

export type PlanAppearance = Partial<
  Record<PlanField, Pick<PlanChange, "value"> & Partial<Pick<PlanChange, "cells">>>
>;
export type PlanCell = Partial<Record<PlanField, PlanChange>>;

export function projectPlan(changes: PlanChange[], cols = 32, parts: Record<number, number> = {}) {
  const reverted = new Set<number>();
  const layers = new Map<number, string>([[0, "Ground"]]);
  const cells = new Map<number, Map<string, PlanCell>>();
  const editedLayers = new Set<number>();
  for (const change of changes) {
    if (change.reverts === null) continue;
    if (change.redo) reverted.delete(change.reverts);
    else reverted.add(change.reverts);
  }
  for (const change of changes) {
    if (change.reverts !== null || reverted.has(change.revision)) continue;
    if (change.kind === "layer") {
      layers.set(change.layer, change.value!);
      const parent = parts[change.layer];
      if (parent !== undefined) editedLayers.add(parent);
    } else if (change.kind === "delete_layer") {
      layers.delete(change.layer);
    }
  }
  for (const [child, parent] of Object.entries(parts)) {
    if (!layers.has(parent)) layers.delete(Number(child));
  }
  for (const change of changes) {
    if (
      change.reverts !== null ||
      reverted.has(change.revision) ||
      !layers.has(change.layer) ||
      change.kind === "layer" ||
      change.kind === "delete_layer"
    )
      continue;
    editedLayers.add(change.layer);
    let layer = cells.get(change.layer);
    if (!layer) cells.set(change.layer, (layer = new Map()));
    for (const index of change.cells ?? [change.z * cols + change.x]) {
      const key = hexKey(index, cols);
      let cell = layer.get(key);
      if (!cell) layer.set(key, (cell = {}));
      cell[change.kind] = change;
    }
  }
  const clearance = new Map<number, Set<number>>();
  for (const change of changes) {
    const first = change.cells?.[0];
    if (
      !change.perimeter?.length ||
      first === undefined ||
      !change.value ||
      cells.get(change.layer)?.get(hexKey(first, cols))?.building !== change
    )
      continue;
    let reserved = clearance.get(change.layer);
    if (!reserved) clearance.set(change.layer, (reserved = new Set()));
    for (const index of change.perimeter) reserved.add(index);
  }
  return { layers, cells, reverted, editedLayers, clearance, parts };
}

// A cleared field reveals the corresponding field on the next visible layer below.
export function visiblePlanCells(
  plan: ReturnType<typeof projectPlan>,
  hidden: Set<number>,
  fieldsForLayer: (layer: number) => readonly PlanField[] = () => PLAN_FIELDS,
) {
  const result = new Map<string, PlanCell>();
  for (const layer of plan.layers.keys()) {
    if (hidden.has(layer)) continue;
    const fields = fieldsForLayer(layer);
    if (!fields.length) continue;
    for (const [key, cell] of plan.cells.get(layer) ?? []) {
      const visible = result.get(key) ?? {};
      for (const field of fields) {
        if (cell[field]?.value != null) visible[field] = cell[field];
      }
      result.set(key, visible);
    }
  }
  return result;
}

export function hexKey(index: number, cols = 32) {
  return `${index % cols},${Math.floor(index / cols)}`;
}

// The server supplies rotated offsets for an even row. On an odd anchor row,
// crossing an odd number of rows shifts the destination one column to the right.
export function buildingCells(
  anchor: number,
  offsets: [number, number][],
  cols: number,
  rows: number,
) {
  const x = anchor % cols,
    z = Math.floor(anchor / cols);
  const cells: number[] = [];
  let outside = false;
  for (const [dx, dz] of offsets) {
    const col = x + dx + (z & 1) * (dz & 1),
      row = z + dz;
    if (col < 0 || row < 0 || col >= cols || row >= rows) outside = true;
    else cells.push(row * cols + col);
  }
  return { cells, outside };
}

export function canToggleChange(change: PlanChange, plan: ReturnType<typeof projectPlan>) {
  if (change.reverts !== null) return false;
  const redo = plan.reverted.has(change.revision);
  if ((change.kind === "delete_layer" && !redo) || (change.kind === "layer" && redo)) {
    const parent = plan.parts[change.layer];
    return parent === undefined || plan.layers.has(parent);
  }
  return (
    plan.layers.has(change.layer) &&
    !(change.kind === "layer" && plan.editedLayers.has(change.layer))
  );
}

export function shortcutTargets(
  changes: PlanChange[],
  editor: string,
  plan: ReturnType<typeof projectPlan>,
) {
  const originals = new Map<number, PlanChange>();
  const redo = new Set<number>();
  for (const change of changes) {
    if (change.reverts === null) {
      originals.set(change.revision, change);
      if (change.editor === editor) redo.clear();
    } else {
      redo.delete(change.reverts);
      if (!change.redo && change.editor === editor) redo.add(change.reverts);
    }
  }
  const undo = changes.findLast(
    (c) =>
      c.editor === editor &&
      c.reverts === null &&
      !plan.reverted.has(c.revision) &&
      canToggleChange(c, plan),
  );
  const restore = [...redo].findLast((rev) => {
    const target = originals.get(rev);
    return target && canToggleChange(target, plan);
  });
  return { undo: undo?.revision, redo: restore };
}
