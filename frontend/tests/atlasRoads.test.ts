import { expect, test } from "bun:test";
import {
  createPavingMotionCache,
  roadOverviewChunks,
  roadOverviewPixels,
} from "../app/utils/atlasRoadOverview";
import {
  atlasRoadBounds,
  createRoadTileLookup,
  roadHexBorders,
  roadOverviewRunRing,
  roadRunRing,
  roadTileQuery,
  roadTileSize,
  roadTilesForView,
  roadTileColor,
} from "../app/utils/atlasRoads";
import { SMALL_HEX_WIDTH, smallHexCenter, smallHexEdgeSegments } from "../app/utils/worldMap";

test("dense paving reuses at most one new texture per drag frame and repaints exact paths at rest", () => {
  const cache = createPavingMotionCache();
  const [chunk] = roadOverviewChunks(Array.from({ length: 28 }, (_, i) => [5, 40, i + 5, 7]));
  const other = { ...chunk! };
  const original = globalThis.document;
  globalThis.document = {
    createElement: () => ({ getContext: () => ({ translate() {} }) }),
  } as unknown as Document;
  let paints = 0;
  const palette = {};
  const draw = (area = chunk!, resolution = 1, factor = 1, overrides = palette) =>
    cache.get(
      area,
      370 / resolution,
      320 / resolution,
      resolution,
      factor,
      overrides,
      () => paints++,
    );
  try {
    cache.beginFrame(true, false);
    const first = draw();
    expect(first).toBeDefined();
    expect(draw(other)).toBeUndefined();
    cache.beginFrame(true, false);
    expect(draw()).toBe(first);
    expect(draw(other)).toBeDefined();
    cache.beginFrame(false, true);
    expect(draw(chunk, 0.95)).toBe(first);
    expect(draw(chunk, 1.2)).toBeUndefined(); // hex borders turn off
    expect(draw(chunk, 0.5)).toBeUndefined();
    cache.beginFrame(false, false);
    expect(draw()).toBeUndefined();
    expect(paints).toBe(2);
    cache.beginFrame(true, false);
    expect(draw(chunk, 1, 0.75)).not.toBe(first);
    cache.beginFrame(true, false);
    draw(chunk, 1, 0.75, { 7: "#ff0000" });
    expect(paints).toBe(4);
    cache.clear();
    cache.beginFrame(false, true);
    expect(draw()).toBeUndefined();
  } finally {
    if (original) globalThis.document = original;
    else Reflect.deleteProperty(globalThis, "document");
  }
});

test("paved runs use staggered small hexes without internal vertical edges", () => {
  const [x, z] = smallHexCenter(1, 3);
  const ring = roadRunRing([1, 3, 3]);
  expect(ring[0]).toEqual(ring.at(-1));
  expect(Math.min(...ring.map(([x]) => x!))).toBeCloseTo(x - SMALL_HEX_WIDTH / 2);
  expect(Math.max(...ring.map(([x]) => x!))).toBeCloseTo(x + SMALL_HEX_WIDTH * 2.5);
  expect(Math.max(...ring.map(([, z]) => z!))).toBeCloseTo(z + 10 / 3);
  expect(ring).toHaveLength(15);
  expect(roadRunRing([1, 1, 3])).toHaveLength(7);
});

test("close paving outlines restore the vertical edges hidden inside each run", () => {
  const borders = roadHexBorders([[28_530, 28_532, 18_903]]);
  expect(borders).toHaveLength(16);
  for (const x of [28_530, 28_531]) {
    expect(borders).toContainEqual(smallHexEdgeSegments([x, 18_903, 1])[0]!);
  }
});

test("paving tiles of different colors share exactly one diagonal edge on staggered rows", () => {
  for (const z of [18_903, 18_904]) {
    const x = 28_530;
    const borders = roadHexBorders([
      [x, x, z, 11],
      [x + (z & 1), x + (z & 1), z + 1, 12],
    ]);
    const [edge] = smallHexEdgeSegments([x, z, 1 << 1]);
    expect(borders).toHaveLength(11);
    expect(borders).toContainEqual(edge!);
    expect(borders).not.toContainEqual([...edge!].reverse());
  }
});

test("road requests accept a wider area than close-up borders but remain bounded", () => {
  expect(atlasRoadBounds([0, 0, 25_000, 25_000], true)).toBeDefined();
  expect(atlasRoadBounds([0, 0, 100_000, 100_000])).toBeUndefined();
});

test("a negative halo row aligns with the last row of the previous paving chunk", () => {
  const halo = roadRunRing([3, 5, -1]);
  const last = roadRunRing([3, 5, 63]);
  for (const [i, point] of halo.entries()) {
    expect(point[0]).toBe(last[i]![0]);
    expect(point[1]! + 320).toBeCloseTo(last[i]![1]!);
  }
});

test("road tiles prioritize visible sections and clamp their overlap to the world", () => {
  const bounds = { minX: 0, minZ: 95_000, maxX: 1_000, maxZ: 96_000 };
  const tiles = roadTilesForView(bounds, roadTileSize(bounds, 7));
  expect(tiles[0]!.visible).toBe(true);
  expect(tiles.at(-1)!.visible).toBe(false);
  const queries = tiles.map((tile) => roadTileQuery(tile));
  for (const q of queries) {
    expect(q.minX).toBeGreaterThanOrEqual(0);
    expect(q.maxZ).toBeLessThanOrEqual(96_000);
  }
  const adjacent = queries.find((q) => q.minX > 0)!;
  expect(adjacent.minX).toBeLessThan(queries[0]!.maxX);
});

test("paving hover resolves the containing staggered hex rather than the nearest paved hex", () => {
  const at = createRoadTileLookup({
    runs: [
      [5, 6, 2, 1],
      [5, 5, 3, 1666976675],
    ],
    truncated: false,
  });
  expect(at(...smallHexCenter(6, 2))).toEqual({ name: "Dirt Road", tier: 1 });
  expect(at(...smallHexCenter(5, 3))).toEqual({ name: "Stone Tile (Gray)", tier: 1 });
  expect(at(...smallHexCenter(6, 3))).toBeUndefined();
  // Below the midpoint between rows, but inside the next row's pointed tip.
  expect(at(...([smallHexCenter(5, 3)[0], 12.2] as const))).toEqual({
    name: "Stone Tile (Gray)",
    tier: 1,
  });
});

test("paving overview runs cover whole, adjoining buckets in world coordinates", () => {
  const west = roadOverviewRunRing([1, 3, 2], 4);
  const east = roadOverviewRunRing([4, 4, 2], 4);
  expect(west[0]).toEqual(west.at(-1));
  expect(west[2]![0]).toBe(east[0]![0]);
  expect(west[2]![0]! - west[0]![0]!).toBeCloseTo(12 * SMALL_HEX_WIDTH);
  expect(west[2]![1]! - west[0]![1]!).toBe(20);
});

test("overview raster chunks retain adjoining pixels for interpolation across seams", () => {
  const chunks = roadOverviewChunks([
    [61, 66, 63, 5],
    [64, 64, 64, 6],
  ]);
  expect(chunks).toHaveLength(4);
  expect(chunks.find(({ x, z }) => x === 0 && z === 0)?.runs).toEqual([
    [61, 65, 63, 5],
    [64, 64, 64, 6],
  ]);
  expect(chunks.find(({ x, z }) => x === 64 && z === 64)?.runs).toEqual([
    [62, 66, 63, 5],
    [64, 64, 64, 6],
  ]);
});

test("bends across overview chunk seams match, without erasing single-cell paths", () => {
  const chunks = roadOverviewChunks([
    [60, 63, 30, 1],
    [63, 64, 31, 1],
    [64, 67, 32, 1],
    [60, 63, 38, 2],
    [64, 67, 38, 3],
  ]);
  const render = (x: number) =>
    roadOverviewPixels(
      chunks.find((c) => c.x === x)!,
      (type) => type!,
    );
  const west = render(0);
  const east = render(64);
  const width = Math.sqrt(west.length);
  // Two overlapping cells (four columns) must match even at the bend.
  const strip = (pixels: Uint32Array, start: number) =>
    pixels.filter((_, i) => i % width >= start && i % width < start + 4);
  const seam = strip(west, width - 4);
  expect(seam).toEqual(strip(east, 0));
  expect(seam).toContain(1);
  expect(seam.filter((pixel) => pixel === 2)).toHaveLength(4);
  expect(seam.filter((pixel) => pixel === 3)).toHaveLength(4);
});

test("fallback paving colors are stable and runs without IDs stay neutral", () => {
  const ids = [17, 18, 19, -91, -2_147_483_648, 2_147_483_647];
  const colors = ids.map((id) => roadTileColor(id));
  expect(colors.every((color) => /^hsl\(\d+\.\d+, 55%, \d+%\)$/.test(color))).toBe(true);
  expect(new Set(colors).size).toBe(ids.length);
  expect(
    ids
      .slice()
      .reverse()
      .map((id) => roadTileColor(id)),
  ).toEqual(colors.slice().reverse());
  expect(roadTileColor(undefined)).toBe("#d2b79a");
});

test("unsampled roads use the fallback tier palette", () => {
  const palette = [
    "#868D98",
    "#C68B50",
    "#929C60",
    "#788FA3",
    "#AB7BB2",
    "#CC6672",
    "#D6AC43",
    "#78BABA",
    "#4D505B",
    "#A9BBC6",
  ];
  expect(palette.map((_, i) => roadTileColor(-91, i + 1))).toEqual(palette);
  expect(roadTileColor(17, 3)).toBe(roadTileColor(12345, 3));
  expect(roadTileColor(17, 11)).toBe(roadTileColor(17));
});

test("sampled paving uses texture colors even when tiles have the same tier", () => {
  expect(roadTileColor(1_890_339_316, 1)).toBe("#798494"); // Gray brick
  expect(roadTileColor(369_582_221, 1)).toBe("#818A94"); // Gray cobblestone
  expect(roadTileColor(508_045_254)).toBe("#708BB2"); // Blue brick without tier metadata
});

test("fertile ground uses its rendered-soil swatch with or without tier metadata", () => {
  expect(roadTileColor(353_777_737, 1)).toBe("#504642");
  expect(roadTileColor(353_777_737)).toBe("#504642");
});

test("ice, snow and gilded paving use material swatches rather than tier fallbacks", () => {
  expect(roadTileColor(992_254_322, 2)).toBe("#75B6C6");
  expect(roadTileColor(1_255_079_031, 2)).toBe("#5A9EB0");
  expect(roadTileColor(1_708_022_223, 2)).toBe("#F3FAFE");
  const gilded = [1_558_761_421, 1_704_798_185, 2_052_023_759, 1_494_255_786, 1_917_169_512];
  expect(gilded.map((id) => roadTileColor(id, 1))).toEqual([
    "#B4B8B7",
    "#B3B5B0",
    "#B3B19C",
    "#B3B2A2",
    "#C6A858",
  ]);
});

test("legacy cobblestone and planks use distinct colors from their material tints", () => {
  const colors = Array.from({ length: 10 }, (_, index) => roadTileColor(index + 2, 1));
  expect(new Set(colors).size).toBe(10);
  expect(roadTileColor(6, 1)).toBe("#1F2451");
  expect(roadTileColor(11, 1)).toBe("#34405C");
});

test("all dirt road IDs share the same tinted material color", () => {
  const ids = [1, 288_550_676, 895_904_764, 1_096_989_728, 1_205_681_772, 1_892_403_282];
  expect(ids.map((id, index) => roadTileColor(id, index + 1))).toEqual(ids.map(() => "#907D6C"));
});
