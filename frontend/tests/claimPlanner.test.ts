import { expect, test } from "bun:test";
import {
  compareClaim,
  projectLiveClaim,
  translateChange,
  type ClaimSnapshot,
} from "../app/utils/claimLayers";
import { buildingGeometry } from "../app/utils/claimBuildingOutline";
import { HEX_WIDTH, hexAt, hexCenter, traceBrush } from "../app/utils/claimBrush";
import {
  hexKey,
  buildingCells,
  shortcutTargets,
  projectPlan,
  visiblePlanCells,
  type PlanChange,
} from "../app/utils/claimPlanner";

function change(revision: number, patch: Partial<PlanChange> = {}): PlanChange {
  return {
    revision,
    x: 2,
    z: 3,
    layer: 0,
    author: "Editor",
    created_at: "2026-12-05T00:00:00Z",
    kind: "tile",
    value: String(revision),
    reverts: null,
    ...patch,
  };
}

test("reverting an older paint stroke preserves the replacement and independent fields", () => {
  const events = [
    change(1),
    change(2),
    change(3, { kind: "building", value: "Kiln" }),
    change(4, { value: null, reverts: 1 }),
  ];
  const render = () => visiblePlanCells(projectPlan(events), new Set()).get("2,3");
  expect(render()?.tile?.revision).toBe(2);
  events.push(change(5, { value: null, reverts: 2 }));
  expect(render()?.tile).toBeUndefined();
  expect(render()?.building?.value).toBe("Kiln");
});

test("clearing or hiding a layer reveals only the fields underneath it", () => {
  const events = [
    change(1),
    change(2, { kind: "layer", layer: 2, value: "Upper" }),
    change(3, { layer: 2 }),
    change(4, { layer: 2, kind: "claim", value: "claimed" }),
    change(5, { layer: 2, value: null }),
  ];
  const plan = projectPlan(events);
  expect(plan.cells.get(2)?.get("2,3")?.tile?.revision).toBe(5);
  const visible = visiblePlanCells(plan, new Set()).get("2,3");
  expect(visible?.tile?.revision).toBe(1);
  expect(visible?.claim?.revision).toBe(4);
  expect(visiblePlanCells(plan, new Set([2])).get("2,3")?.claim).toBeUndefined();
  events.push(change(6, { layer: 2, value: null, reverts: 5 }));
  expect(visiblePlanCells(projectPlan(events), new Set()).get("2,3")?.tile?.revision).toBe(3);
});

test("redo restores a whole stroke in its original order, behind later edits", () => {
  const events = [
    change(1, { cells: [0, 1, 2], editor: "a" }),
    change(2, { cells: [1], editor: "b" }),
    change(3, { reverts: 1, editor: "a" }),
  ];
  const render = () => visiblePlanCells(projectPlan(events), new Set());
  expect(render().get("0,0")).toBeUndefined();
  expect(render().get("1,0")?.tile?.revision).toBe(2);
  expect(shortcutTargets(events, "a", projectPlan(events))).toEqual({ undo: undefined, redo: 1 });
  events.push(change(4, { reverts: 1, redo: true, editor: "a" }));
  expect(render().get("0,0")?.tile?.revision).toBe(1);
  expect(render().get("1,0")?.tile?.revision).toBe(2);
  expect(render().get("2,0")?.tile?.revision).toBe(1);
  expect(shortcutTargets(events, "a", projectPlan(events))).toEqual({ undo: 1, redo: undefined });
  events.push(change(5, { reverts: 1, editor: "a" }), change(6, { editor: "b" }));
  expect(shortcutTargets(events, "a", projectPlan(events)).redo).toBe(1);
  events.push(change(7, { editor: "a" }));
  expect(shortcutTargets(events, "a", projectPlan(events))).toEqual({ undo: 7, redo: undefined });
});

test("fast strokes cover intervening hexes and respect staggered edges", () => {
  const indices = new Set<number>();
  traceBrush(hexCenter(0), hexCenter(31), (i) => indices.add(i));
  expect([...indices]).toEqual(Array.from({ length: 32 }, (_, i) => i));
  for (let index = 0; index < 1024; index++) {
    const { x, y } = hexCenter(index);
    expect(hexAt(x, y)).toBe(index);
  }
  expect(hexAt(0, 0)).toBe(-1);
});

test("imported buildings use the board stride and only reserve clearance while present", () => {
  const cols = 61,
    rows = 40;
  const anchor = 35 * cols + 39;
  const occupied = buildingCells(
    anchor,
    [
      [0, 0],
      [0, 1],
    ],
    cols,
    rows,
  );
  expect(occupied).toEqual({ cells: [anchor, anchor + cols + 1], outside: false });
  expect(buildingCells(36 * cols - 1, [[0, 1]], cols, rows).outside).toBe(true);
  for (const index of occupied.cells) {
    const p = hexCenter(index, cols);
    expect(hexAt(p.x, p.y, cols, rows)).toBe(index);
  }
  const b = change(1, {
    kind: "building",
    cells: occupied.cells,
    value: "Workshop",
    perimeter: [anchor + 1],
  });
  const clear = change(2, { kind: "building", cells: b.cells, value: null });
  const reserved = (events: PlanChange[]) =>
    projectPlan(events, cols)
      .clearance.get(0)
      ?.has(anchor + 1) ?? false;
  expect(reserved([b])).toBe(true);
  expect(reserved([b, clear])).toBe(false);
  expect(reserved([b, clear, change(3, { reverts: 2 })])).toBe(true);
});

test("live comparison distinguishes anchor and facing, and stays aligned after northwest growth", () => {
  const initial = { cols: 32, rows: 32, grid_x: 0, grid_z: 0, grid_version: 0 };
  const expanded = { cols: 44, rows: 44, grid_x: -12, grid_z: -12, grid_version: 1 };
  const b = change(1, {
    kind: "building",
    value: "Kiln",
    building_id: 9,
    direction: 2,
    x: 3,
    z: 2,
    cells: [67, 68],
    perimeter: [66],
  });
  const moved = translateChange(b, initial, expanded);
  const snap: ClaimSnapshot = {
    left: 0,
    top: 0,
    cols: 32,
    rows: 32,
    claimed: [],
    paving: {},
    buildings: [{ id: 9, name: "Kiln", direction: 2, anchor: 67, cells: [67, 68] }],
  };
  function marks(design: PlanChange[]) {
    return compareClaim(
      projectLiveClaim(snap, expanded),
      visiblePlanCells(projectPlan(design, 44), new Set()),
    ).marks;
  }
  expect(moved.perimeter).toEqual([14 * 44 + 14]);
  expect(marks([moved]).get("15,14")?.status).toBe("match");
  expect(marks([{ ...moved, direction: 4 }]).get("15,14")?.status).toBe("different");
  expect(marks([]).get("15,14")?.status).toBe("live");
  snap.buildings = [];
  expect(marks([moved]).get("15,14")?.status).toBe("planned");
});

test("building contours follow the visible instance, including holes and touching identical buildings", () => {
  const cols = 12,
    center = 4 * cols + 5;
  // Clockwise from upper-right, around an even row.
  const ring = [
    center - cols,
    center + 1,
    center + cols,
    center + cols - 1,
    center - 1,
    center - cols - 1,
  ];
  const hall = change(1, { kind: "building", value: "Hall", x: 5, z: 4, cells: [center, ...ring] });
  const visible = (events: PlanChange[]) =>
    buildingGeometry(visiblePlanCells(projectPlan(events, cols), new Set()));
  const full = visible([hall]);
  expect(full.borders.has("5,4")).toBe(false);
  expect(full.labels).toHaveLength(1);
  expect(full.labels[0]?.width).toBeCloseTo(3 * HEX_WIDTH);
  const hollow = visible([{ ...hall, cells: ring }]);
  for (let side = 0; side < 6; side++) {
    const i = ring[side]!,
      key = hexKey(i, cols);
    const inward = 1 << ((side + 3) % 6);
    expect(full.borders.get(key)! & inward).toBe(0);
    expect(hollow.borders.get(key)! & inward).toBe(inward);
  }
  const neighbor = change(2, { kind: "building", value: "Hall", x: 6, z: 4, cells: [center + 1] });
  const separate = visible([hall, neighbor]);
  expect(separate.labels).toHaveLength(2);
  expect(separate.borders.get("5,4")).toBe(1 << 1);
  expect(separate.borders.get("6,4")).toBe(63);
});

test("deleting an imported group removes its layers and restores their prior contents on undo", () => {
  const parts = { 2: 1, 3: 1 };
  const events = [
    change(1, { kind: "layer", layer: 1, value: "Imported" }),
    change(2, { kind: "layer", layer: 2, value: "Buildings" }),
    change(3, { kind: "layer", layer: 3, value: "More buildings" }),
    change(4, { kind: "building", layer: 2, value: "Mill", cells: [0, 1], perimeter: [2] }),
    change(5, { kind: "delete_layer", layer: 3, value: null }),
    change(6, { kind: "delete_layer", layer: 1, value: null, editor: "a" }),
  ];
  const render = () => projectPlan(events, 32, parts);
  expect([...render().layers.keys()]).toEqual([0]);
  expect(render().clearance.size).toBe(0);
  expect(shortcutTargets(events, "a", render()).undo).toBe(6);
  events.push(change(7, { kind: "delete_layer", layer: 1, value: null, reverts: 6, editor: "a" }));
  expect([...render().layers.keys()]).toEqual([0, 1, 2]);
  expect(render().clearance.get(2)?.has(2)).toBe(true);
  expect(visiblePlanCells(render(), new Set()).get("1,0")?.building?.value).toBe("Mill");
  expect(shortcutTargets(events, "a", render()).redo).toBe(6);
  events.push(
    change(8, { kind: "delete_layer", layer: 1, value: null, reverts: 6, redo: true, editor: "a" }),
  );
  expect([...render().layers.keys()]).toEqual([0]);
});
