import { boardTerrain, boardPaving } from "../app/utils/claimTerrain";
import { expect, test } from "bun:test";
import {
  compareClaim,
  projectLiveClaim,
  translateChange,
  type ClaimSnapshot,
} from "../app/utils/claimLayers";
import {
  boxIndices,
  emptySelection,
  inspectSelection,
  movableSelection,
  selectionPath,
  pickSelection,
} from "../app/utils/claimSelection";
import { buildingGeometry } from "../app/utils/claimBuildingOutline";
import {
  bigHexAt,
  bigHexCells,
  HEX_WIDTH,
  hexAt,
  hexCenter,
  traceBrush,
} from "../app/utils/claimBrush";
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

test("layer type filters reveal lower paving independently of buildings and claimed tiles", () => {
  const plan = projectPlan([
    change(1),
    change(2, { layer: 2, kind: "layer", value: "Upper" }),
    change(3, { layer: 2 }),
    change(4, { layer: 2, kind: "building", value: "House" }),
    change(5, { kind: "claim", value: "claimed" }),
  ]);
  const cell = visiblePlanCells(plan, new Set(), (layer) =>
    layer === 2 ? ["building"] : ["tile"],
  ).get("2,3");
  expect(cell?.tile?.revision).toBe(1);
  expect(cell?.building?.revision).toBe(4);
  expect(cell?.claim).toBeUndefined();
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

test("hiding buildings in a comparison exposes the paving and claim beneath both layouts", () => {
  const grid = { cols: 32, rows: 32, grid_x: 0, grid_z: 0, grid_version: 0 };
  const snapshot = {
    left: 0,
    top: 0,
    cols: 32,
    rows: 32,
    claimed: [67],
    paving: { 1: [67] },
    buildings: [{ id: 9, name: "Kiln", direction: 2, anchor: 67, cells: [67, 68] }],
  };
  const plan = projectPlan([
    change(1, { kind: "building", value: "Marker", cells: [67] }),
    change(2, { kind: "tile", value: "5", cells: [67] }),
  ]);
  const hidden = compareClaim(
    projectLiveClaim(snapshot, grid, ["tile", "claim"]),
    visiblePlanCells(plan, new Set(), () => ["tile", "claim"]),
  );
  expect(hidden.marks.size).toBe(0);
  expect(hidden.cells.get("3,2")?.building).toBeUndefined();
  expect(hidden.cells.get("3,2")?.tile?.value).toBe("5");
  expect(hidden.cells.get("3,2")?.claim?.value).toBe("claimed");
  expect(visiblePlanCells(plan, new Set()).get("3,2")?.building?.value).toBe("Marker");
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

test("selection distinguishes building instances, whole footprints and underlying tiles", () => {
  const grid = { grid_x: -6, grid_z: 0, cols: 8, rows: 8, grid_version: 1 };
  const hall = change(1, {
    kind: "building",
    value: "Hall",
    x: 2,
    z: 2,
    cells: [18, 19],
    perimeter: [26],
  });
  const neighbor = change(2, { ...hall, revision: 2, x: 4, cells: [20] });
  const events = [hall, neighbor];
  const cells = visiblePlanCells(projectPlan(events, grid.cols), new Set());
  const first = pickSelection(emptySelection(), cells, grid, [19], false, false);
  expect([...inspectSelection(first, cells, grid).indices]).toEqual([18, 19]);
  const mixed = pickSelection(first, cells, grid, [18, 19, 20, 21], true, false);
  expect(mixed.buildings.size).toBe(2);
  expect(mixed.tiles.size).toBe(1);
  expect(pickSelection(mixed, cells, grid, [18], true, false).buildings.size).toBe(1);
  const under = pickSelection(mixed, cells, grid, [19], false, true);
  expect([...inspectSelection(under, cells, grid).indices]).toEqual([19]);
  expect(under.buildings.size).toBe(0);
  const grown = { ...grid, cols: 12, grid_x: -10, grid_z: -2 };
  const shifted = events.map((c) => translateChange(c, grid, grown));
  const visible = visiblePlanCells(projectPlan(shifted, grown.cols), new Set());
  expect([...inspectSelection(mixed, visible, grown).indices].sort((a, b) => a - b)).toEqual([
    54, 55, 56, 57,
  ]);
  expect(inspectSelection(mixed, new Map(), grown).buildings.size).toBe(0);
});

test("box selection uses centers on staggered rows in either drag direction", () => {
  expect(boxIndices(1, 11, 5)).toEqual([1, 11]);
  expect(boxIndices(12, 1, 5)).toEqual([1, 2, 6, 11, 12]);
  expect(boxIndices(1, 12, 5)).toEqual(boxIndices(12, 1, 5));
});

test("move payloads include whole selected buildings and only editable picked tile fields", () => {
  const grid = { grid_x: -2, grid_z: -4, cols: 8, rows: 8, grid_version: 1 };
  const events = [
    change(1, { kind: "claim", value: "claimed", cells: [17, 18, 19] }),
    change(2, { kind: "tile", cells: [18, 19, 20] }),
    change(3, { kind: "building", cells: [22, 23], perimeter: [14], value: "Hall" }),
  ];
  const cells = visiblePlanCells(projectPlan(events, 8), new Set());
  cells.set("5,2", { tile: change(0) }); // read-only live reference
  const picked = pickSelection(emptySelection(), cells, grid, [18, 19, 21, 23, 24], false, false);
  const selected = inspectSelection(picked, cells, grid);
  const move = movableSelection(picked, selected.buildings, cells, grid);
  expect(move.items).toEqual([
    { revision: 2, cells: [18, 19] },
    { revision: 1, cells: [18, 19] },
    { revision: 3 },
  ]);
  expect([...move.occupied]).toEqual([18, 19, 22, 23]);
  expect([...move.perimeter]).toEqual([14]);
});

test("selection preview joins adjacent cells, retains holes and does not wrap at grid edges", () => {
  const rings = (cells: number[]) => selectionPath(new Set(cells), 6).match(/M/g)?.length;
  expect(rings([5, 6])).toBe(2);
  expect(rings([6, 7, 14, 19, 18, 12])).toBe(2); // six neighbors of cell 13
  expect(rings([6, 7, 14, 19, 18, 12, 13])).toBe(1);
});

test("big hexes paint the seven enclosed tiles and stay aligned after growth", () => {
  const origin: [number, number] = [70, -38];
  const cells = (i: number) => bigHexCells(bigHexAt(hexCenter(i, 16), origin), 16, 12);
  for (const [center, expected] of [
    [86, [70, 71, 85, 86, 87, 102, 103]], // odd center row
    [40, [23, 24, 39, 40, 41, 55, 56]], // even center row
  ] as const) {
    for (const i of expected) expect(cells(i)).toEqual([...expected]);
    const expanded = (i: number) => (Math.floor(i / 16) + 12) * 28 + (i % 16) + 12;
    const target = bigHexAt(hexCenter(expanded(center), 28), [58, -50]);
    expect(bigHexCells(target, 28, 24)).toEqual(expected.map(expanded));
  }
  expect(bigHexCells({ row: 0, col: 0 }, 16, 12)).toEqual([0, 1, 16]);
  expect(bigHexCells({ row: 2, col: -1 }, 16, 12)).toEqual([32]);
});

test("the pointer picks the outlined big hex even inside a shared corner tile", () => {
  const origin: [number, number] = [70, -38];
  const center = hexCenter(86, 16);
  const top = { x: center.x, y: center.y - 60 };
  // This vertex is shared by the center hex and its northwest and northeast neighbors.
  const inside = bigHexAt({ x: top.x, y: top.y + 2 }, origin);
  const west = bigHexAt({ x: top.x - 2, y: top.y - 2 }, origin);
  const east = bigHexAt({ x: top.x + 2, y: top.y - 2 }, origin);
  expect([inside.col, inside.row]).toEqual([6, 5]);
  expect([west.col, west.row]).toEqual([5, 2]);
  expect([east.col, east.row]).toEqual([8, 2]);
  for (const hex of [inside, west, east])
    expect(bigHexCells(hex, 16, 12)).not.toContain(hexAt(top.x, top.y, 16, 12));
});

test("surroundings are clipped and reindexed onto the editable grid, including its corners", () => {
  const terrain = { samples: Array.from({ length: 42 }, (_, i) => i), palette: [] };
  const paving = new Map(terrain.samples.map((i) => [i, String(i)]));
  const indices = [16, 17, 18, 23, 24, 25];
  expect(boardTerrain(terrain, 3, 2, 2).samples).toEqual(indices);
  expect([...boardPaving(paving, 3, 2, 2)]).toEqual(indices.map((i, local) => [local, String(i)]));
  expect(boardTerrain(terrain, 7, 6, 0)).toBe(terrain);
  expect(boardPaving(paving, 7, 6, 0)).toBe(paving);
});
