import { claimBuildingBounds, type ClaimDetailBounds } from "./claimMapDetails";
import { PAVING_TEXTURE_COLORS } from "./pavingColors";
import { PAVING_TILE_DETAILS } from "./pavingPreviewCatalog";
import {
  SMALL_HEX_ROW_HEIGHT,
  SMALL_HEX_WIDTH,
  smallHexCenter,
  smallHexEdgeSegments,
} from "./worldMap";

export const ROAD_MAX_RESOLUTION = 12;
const MAX_SPAN = 8192;

// Older API versions omit the type; those tiles keep their original color.
export type RoadRun = [firstX: number, lastX: number, z: number, tileTypeId?: number];
export interface AtlasRoadsResponse {
  runs: RoadRun[];
  tiers?: Record<number, number>;
  truncated: boolean;
  visibleOnly?: boolean;
  // A value above one means the runs are in overview bucket coordinates.
  scale?: number;
}

export interface RoadTileDetails {
  name: string;
  tier?: number;
}

export function createRoadTileLookup(data: AtlasRoadsResponse) {
  const rows = new Map<number, RoadRun[]>();
  const materials = new Map<number | undefined, RoadTileDetails>();
  // Overview buckets can cover several materials and empty hexes.
  if ((data.scale ?? 1) === 1) {
    for (const run of data.runs) {
      const [, , z, id] = run;
      let row = rows.get(z);
      if (!row) rows.set(z, (row = []));
      row.push(run);
      if (materials.has(id)) continue;
      const entry = id === undefined ? undefined : PAVING_TILE_DETAILS.get(id);
      const tier = id === undefined ? undefined : (data.tiers?.[id] ?? entry?.tier);
      materials.set(id, {
        name: entry?.name ?? (id === undefined ? "Paving" : `Paving #${id}`),
        tier: tier !== undefined && tier > 0 ? tier : undefined,
      });
    }
  }
  for (const row of rows.values()) row.sort((a, b) => a[0] - b[0]);

  return (worldX: number, worldZ: number): RoadTileDetails | undefined => {
    const south = Math.floor(worldZ / SMALL_HEX_ROW_HEIGHT);
    let x = 0;
    let z = south;
    let nearest = Infinity;
    // The hex containing the pointer has the closest center. Check both
    // neighboring staggered rows before testing whether that hex is paved.
    for (const row of [south, south + 1]) {
      const column = Math.round(worldX / SMALL_HEX_WIDTH - (row % 2) / 2);
      const [centerX, centerZ] = smallHexCenter(column, row);
      const distance = (worldX - centerX) ** 2 + (worldZ - centerZ) ** 2;
      if (distance < nearest) {
        nearest = distance;
        x = column;
        z = row;
      }
    }
    const runs = rows.get(z);
    if (!runs) return;
    let start = 0;
    let end = runs.length;
    while (start < end) {
      const mid = (start + end) >>> 1;
      const [first, last, , id] = runs[mid]!;
      if (x < first) end = mid;
      else if (x > last) start = mid + 1;
      else return materials.get(id);
    }
  };
}

const ROAD_TIER_COLORS = [
  "#868D98",
  "#C68B50", // Clay-orange paving
  "#929C60", // Olive paving
  "#788FA3", // Blue-gray paving
  "#AB7BB2",
  "#CC6672",
  "#D6AC43",
  "#78BABA",
  "#4D505B",
  "#A9BBC6",
] as const;

export function roadTileColor(tileTypeId: number | undefined, tier?: number): string {
  const textureColor = tileTypeId === undefined ? undefined : PAVING_TEXTURE_COLORS[tileTypeId];
  if (textureColor) return textureColor;
  const tierColor = tier === undefined ? undefined : ROAD_TIER_COLORS[tier - 1];
  if (tierColor) return tierColor;
  if (tileTypeId === undefined) return "#d2b79a";
  // Golden-ratio hashing spreads consecutive IDs around the hue wheel.
  // Unknown tiers fall back to a stable tile-type color.
  const hash = Math.imul(tileTypeId, 0x9e3779b9) >>> 0;
  const hue = (hash / 0x1_0000_0000) * 360;
  const lightness = [64, 70, 76][hash % 3];
  return `hsl(${hue.toFixed(2)}, 55%, ${lightness}%)`;
}

export function atlasRoadBounds(extent: number[], buffered = false) {
  const bounds = claimBuildingBounds(extent, buffered);
  if (bounds && bounds.maxX - bounds.minX < MAX_SPAN && bounds.maxZ - bounds.minZ < MAX_SPAN) {
    return bounds;
  }
}

export interface RoadTile extends ClaimDetailBounds {
  key: string;
  size: number;
  visible: boolean;
}

// Tile boundaries must line up with the 64-cell render chunks, including at
// coarser API scales. Aim for roughly one tile per 950 CSS pixels, with a
// floor on the size for very large viewports to bound request fan-out.
export function roadTileSize(bounds: ClaimDetailBounds, resolution: number) {
  const width = bounds.maxX - bounds.minX + 1;
  const height = bounds.maxZ - bounds.minZ + 1;
  const level = Math.round(Math.log2(180 * resolution));
  const minLevel = Math.ceil(Math.log2(Math.max(width, height) / 3));
  return 2 ** Math.min(11, Math.max(6, minLevel, level));
}

export function roadTilesForView(bounds: ClaimDetailBounds, size: number): RoadTile[] {
  const width = bounds.maxX - bounds.minX + 1;
  const height = bounds.maxZ - bounds.minZ + 1;
  const cx = (bounds.minX + bounds.maxX) / 2;
  const cz = (bounds.minZ + bounds.maxZ) / 2;
  const padX = Math.min(size, width * 0.4);
  const padZ = Math.min(size, height * 0.4);
  const start = (min: number) => Math.max(0, Math.floor(min / size) * size);
  const tiles: RoadTile[] = [];
  for (let x = start(bounds.minX - padX); x <= Math.min(96_000, bounds.maxX + padX); x += size) {
    for (let z = start(bounds.minZ - padZ); z <= Math.min(96_000, bounds.maxZ + padZ); z += size) {
      const maxX = Math.min(96_000, x + size - 1);
      const maxZ = Math.min(96_000, z + size - 1);
      tiles.push({
        key: `${size}/${x}/${z}`,
        size,
        minX: x,
        minZ: z,
        maxX,
        maxZ,
        visible: x <= bounds.maxX && maxX >= bounds.minX && z <= bounds.maxZ && maxZ >= bounds.minZ,
      });
    }
  }
  const distance = (tile: RoadTile) =>
    (tile.minX + size / 2 - cx) ** 2 + (tile.minZ + size / 2 - cz) ** 2;
  return tiles.sort((a, b) => Number(b.visible) - Number(a.visible) || distance(a) - distance(b));
}

export function roadTileQuery(tile: RoadTile, regions?: string) {
  // Two neighboring pixels at even the coarsest possible overview scale.
  // Only the tile interior is drawn, so edge filtering has real neighbors.
  const pad = Math.max(2, tile.size / 32);
  return {
    minX: Math.max(0, tile.minX - pad),
    minZ: Math.max(0, tile.minZ - pad),
    maxX: Math.min(96_000, tile.maxX + pad),
    maxZ: Math.min(96_000, tile.maxZ + pad),
    overview: true,
    regions,
  };
}

export function roadRunRing([firstX, lastX, z]: RoadRun): number[][] {
  // A chunk's southern halo includes row -1. It is still staggered east.
  const cx = (firstX + (z & 1) / 2) * SMALL_HEX_WIDTH;
  const cz = z * SMALL_HEX_ROW_HEIGHT;
  const radius = 10 / 3;
  const shoulder = radius / 2;
  const inner = SMALL_HEX_WIDTH / 2;
  const left = [cx - inner, cz - shoulder];
  const ring = [left, [cx - inner, cz + shoulder]];
  const count = lastX - firstX + 1;
  // Adjacent hexes share a vertical edge. Walk the outside of the run
  // instead of generating overlapping polygons and seams for every tile.
  for (let i = 0; i < count; i++) {
    const x = cx + i * SMALL_HEX_WIDTH;
    ring.push([x, cz + radius], [x + inner, cz + shoulder]);
  }
  ring.push([cx + (count - 1) * SMALL_HEX_WIDTH + inner, cz - shoulder]);
  for (let i = count - 1; i >= 0; i--) {
    const x = cx + i * SMALL_HEX_WIDTH;
    ring.push([x, cz - radius], i === 0 ? left : [x - inner, cz - shoulder]);
  }
  return ring;
}

export function roadHexBorders(runs: readonly RoadRun[]): number[][][] {
  const rows = new Map<number, Set<number>>();
  for (const [firstX, lastX, z] of runs) {
    let row = rows.get(z);
    if (!row) rows.set(z, (row = new Set()));
    for (let x = firstX; x <= lastX; x++) row.add(x);
  }
  const segments: number[][][] = [];
  for (const [z, row] of rows) {
    const south = rows.get(z - 1);
    const odd = z & 1;
    for (const x of row) {
      // Always draw E, NE and NW. Only draw their counterparts on the
      // perimeter, so neighbors of any paving color share a single stroke.
      let mask = 0b000111;
      if (!row.has(x - 1)) mask |= 1 << 3;
      if (!south?.has(x + odd - 1)) mask |= 1 << 4;
      if (!south?.has(x + odd)) mask |= 1 << 5;
      segments.push(...smallHexEdgeSegments([x, z, mask]));
    }
  }
  return segments;
}

export function roadOverviewRunRing([firstX, lastX, z]: RoadRun, scale: number): number[][] {
  const west = (firstX * scale - 0.25) * SMALL_HEX_WIDTH;
  const east = ((lastX + 1) * scale - 0.25) * SMALL_HEX_WIDTH;
  const south = (z * scale - 0.5) * SMALL_HEX_ROW_HEIGHT;
  const north = ((z + 1) * scale - 0.5) * SMALL_HEX_ROW_HEIGHT;
  return [
    [west, south],
    [west, north],
    [east, north],
    [east, south],
    [west, south],
  ];
}
