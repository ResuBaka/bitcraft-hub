import type { ClaimDetailBounds } from "./claimMapDetails";
import type { WorldMapRegion } from "./worldMap";
import { SMALL_HEX_ROW_HEIGHT, SMALL_HEX_WIDTH, smallHexCenter } from "./worldMap";

export const MAX_RESOURCE_FILTERS = 8;
export const RESOURCE_MAX_RESOLUTION = 4;
export const RESOURCE_CLUSTER_BASE = 48;
const MAX_CLUSTER_LEVEL = 8;
const MAX_CLUSTER_CELLS = 4096;
const MAX_WORLD_CELL = 96_000;
const SMALL_CELLS_PER_CHUNK = 96;

export function atlasResourceIconSize(resolution: number) {
  // Each zoom step halves resolution. Grow by six pixels per step, with
  // half-pixel increments during animations and a cap at close zoom.
  const pixels = 12 + 6 * Math.log2(RESOURCE_MAX_RESOLUTION / resolution);
  return Math.max(12, Math.min(26, Math.round(pixels * 2) / 2));
}

export interface AtlasResourceType {
  id: number;
  name: string;
  tag: string;
  tier: number;
  icon_asset_name?: string;
}

export function atlasResourceIconUrl(asset: string | undefined, iconDomain: string) {
  const root = iconDomain.trim().replace(/\/+$/, "");
  if (!root) return;
  const name = asset
    ?.trim()
    .replace(/\[([^\]]+)\]$/, (_, choices: string) => (choices.split(",")[0] ?? "").trim());
  if (!name) return;
  const parts = name.split("/");
  if (parts.some((part) => !part || part === "." || part === ".." || part.includes("\\"))) return;
  return `${root}/${parts.map(encodeURIComponent).join("/")}.webp`;
}

export interface AtlasResourcesResponse {
  nodes: [x: number, z: number, id: number][];
  truncated: boolean;
}

// Batch crowded nodes separately so an entire grove doesn't become one
// overlapping sprite. Measure spacing only when the data changes, not on zoom.
export function groupResourceNodes(nodes: AtlasResourcesResponse["nodes"]) {
  // Include two columns of padding on either side for edge-of-world lookups.
  const key = (x: number, z: number) => z * (MAX_WORLD_CELL + 5) + x;
  const occupied = new Set(nodes.map(([x, z]) => key(x, z)));
  const batches = new Map<
    string,
    {
      resourceId: number;
      spacing: number;
      points: [number, number][];
    }
  >();
  for (const [x, z, resourceId] of nodes) {
    // Offset rows shift by half a cell. A neighbor in the next row may
    // be on either side of the current column.
    let spacing = 3;
    for (let dz = -2; dz <= 2; dz++) {
      for (let dx = -2; dx <= 2; dx++) {
        if ((!dx && !dz) || !occupied.has(key(x + dx, z + dz))) continue;
        const offset = dx + (((z + dz) & 1) - (z & 1)) / 2;
        const distance = Math.max(Math.abs(dz), Math.abs(offset) + Math.abs(dz) / 2);
        spacing = Math.min(spacing, distance);
      }
    }
    const batchKey = `${resourceId}:${spacing}`;
    let batch = batches.get(batchKey);
    if (!batch) {
      batch = { resourceId, spacing, points: [] };
      batches.set(batchKey, batch);
    }
    batch.points.push(smallHexCenter(x, z));
  }
  return batches.values();
}

export function resourceSpriteSize(resolution: number, spacing: number) {
  // Allow a few pixels for transparent sprite margins.
  const room = 3 + (spacing * SMALL_HEX_WIDTH) / resolution;
  return Math.min(atlasResourceIconSize(resolution), Math.max(8, Math.round(room * 2) / 2));
}

export interface AtlasResourceClustersResponse {
  clusters: [
    bucketX: number,
    bucketZ: number,
    count: number,
    dominantResourceId: number,
    centerX2?: number,
    centerZ?: number,
  ][];
  partial: boolean;
}

export function clusterCellSize(level: number) {
  return RESOURCE_CLUSTER_BASE * 2 ** level;
}

export function resourceClusterBounds(bounds: ClaimDetailBounds, level: number): ClaimDetailBounds {
  const size = clusterCellSize(level);
  return {
    minX: Math.floor(bounds.minX / size),
    maxX: Math.floor(bounds.maxX / size),
    minZ: Math.floor(bounds.minZ / size),
    maxZ: Math.floor(bounds.maxZ / size),
  };
}

export function resourceClusterBoundsFit(bounds: ClaimDetailBounds) {
  return (bounds.maxX - bounds.minX + 1) * (bounds.maxZ - bounds.minZ + 1) <= MAX_CLUSTER_CELLS;
}

export function resourceClusterLevel(bounds: ClaimDetailBounds, resolution: number) {
  // Sample more finely than we label: a patch usually spans several cells.
  const target = (32 * resolution) / SMALL_HEX_ROW_HEIGHT;
  let level = Math.min(
    MAX_CLUSTER_LEVEL,
    Math.max(0, Math.round(Math.log2(target / RESOURCE_CLUSTER_BASE))),
  );
  while (
    level < MAX_CLUSTER_LEVEL &&
    !resourceClusterBoundsFit(resourceClusterBounds(bounds, level))
  )
    level++;
  return level;
}

export function resourceClusterExtent(
  x: number,
  z: number,
  level: number,
): [number, number, number, number] {
  const size = clusterCellSize(level);
  return [
    x * size * SMALL_HEX_WIDTH,
    z * size * SMALL_HEX_ROW_HEIGHT,
    (x + 1) * size * SMALL_HEX_WIDTH,
    (z + 1) * size * SMALL_HEX_ROW_HEIGHT,
  ];
}

export function resourceClusterCenter(
  [x, z, , , centerX2, centerZ]: AtlasResourceClustersResponse["clusters"][number],
  level: number,
): [number, number] {
  const size = clusterCellSize(level);
  return [
    (centerX2 === undefined ? (x + 0.5) * size : centerX2 / 2) * SMALL_HEX_WIDTH,
    (centerZ ?? (z + 0.5) * size) * SMALL_HEX_ROW_HEIGHT,
  ];
}

// Reuse samples at fractional zooms. Quantizing to half a cell lets a cluster
// split without rebuilding the labels on every frame of a wheel gesture.
export function resourceClusterRadius(level: number, resolution: number) {
  const cellPixels = (clusterCellSize(level) * SMALL_HEX_ROW_HEIGHT) / resolution;
  return Math.max(1, Math.min(4.5, Math.round((100 / cellPixels) * 2) / 2));
}

// Find local peaks first, then assign each sample to its nearest peak of the
// same type. Never follow a chain of neighboring cells across an island.
export function placeResourceClusters(
  clusters: AtlasResourceClustersResponse["clusters"],
  level: number,
  radius: number,
) {
  const cell = clusterCellSize(level) * SMALL_HEX_ROW_HEIGHT;
  const samples = clusters.map((row) => {
    const [x, z, count, id] = row;
    const [px, pz] = resourceClusterCenter(row, level);
    return { x, z, px, pz, count, id, density: 0, distance: Infinity, group: -1 };
  });
  // The API returns one sample per cell. Look up only cells within range.
  const key = (x: number, z: number) => z * MAX_WORLD_CELL + x;
  const grid = new Map(samples.map((s) => [key(s.x, s.z), s]));
  type Sample = (typeof samples)[number];
  function nearby(sample: Sample, range: number, visit: (other: Sample, d2: number) => void) {
    const rings = Math.ceil(range);
    const limit = (range * cell) ** 2;
    for (let dx = -rings; dx <= rings; dx++) {
      for (let dz = -rings; dz <= rings; dz++) {
        const other = grid.get(key(sample.x + dx, sample.z + dz));
        if (!other || other.id !== sample.id) continue;
        const d2 = (sample.px - other.px) ** 2 + (sample.pz - other.pz) ** 2;
        if (d2 < limit) visit(other, d2);
      }
    }
  }
  // Score at a fixed scale so the strongest peaks persist as the radius shrinks.
  for (const sample of samples) {
    nearby(sample, 2, (other, d2) => {
      sample.density += other.count * (1 - d2 / (2 * cell) ** 2) ** 2;
    });
  }
  samples.sort((a, b) => b.density - a.density || b.count - a.count || a.x - b.x || a.z - b.z);
  const groups: Sample[][] = [];
  for (const seed of samples) {
    if (seed.group !== -1) continue;
    const group = groups.length;
    groups.push([]);
    nearby(seed, radius, (other, d2) => {
      if (d2 >= other.distance) return;
      other.group = group;
      other.distance = d2;
    });
  }
  // Assign only after every peak has had a chance to claim its neighbors.
  for (const sample of samples) groups[sample.group]!.push(sample);
  return groups.map((members) => {
    const first = members[0]!;
    const extent = resourceClusterExtent(first.x, first.z, level);
    let count = 0;
    let cx = 0;
    let cz = 0;
    for (const sample of members) {
      count += sample.count;
      const weight = sample.count / count;
      cx += (sample.px - cx) * weight;
      cz += (sample.pz - cz) * weight;
      const bounds = resourceClusterExtent(sample.x, sample.z, level);
      extent[0] = Math.min(extent[0], bounds[0]);
      extent[1] = Math.min(extent[1], bounds[1]);
      extent[2] = Math.max(extent[2], bounds[2]);
      extent[3] = Math.max(extent[3], bounds[3]);
    }
    // A crescent of resources around a bay can put its mean over empty water.
    // Keep the weighted center only if there are deposits close to it.
    const distance = (s: Sample) => (s.px - cx) ** 2 + (s.pz - cz) ** 2;
    const closest = members.reduce((a, b) => (distance(a) <= distance(b) ? a : b));
    const center: [number, number] =
      distance(closest) > (cell * 0.6) ** 2 ? [closest.px, closest.pz] : [cx, cz];
    return { id: first.id, center, count, extent };
  });
}

export function resourceClusterWorldBounds(
  bounds: ClaimDetailBounds,
  level: number,
): ClaimDetailBounds {
  const size = clusterCellSize(level);
  return {
    minX: bounds.minX * size,
    maxX: Math.min(MAX_WORLD_CELL, (bounds.maxX + 1) * size - 1),
    minZ: bounds.minZ * size,
    maxZ: Math.min(MAX_WORLD_CELL, (bounds.maxZ + 1) * size - 1),
  };
}

export function atlasResourceIds(ids: readonly number[]): number[] {
  return [
    ...new Set(
      ids.filter((id) => Number.isInteger(id) && id >= -2_147_483_648 && id <= 2_147_483_647),
    ),
  ]
    .slice(0, MAX_RESOURCE_FILTERS)
    .sort((a, b) => a - b);
}

export function atlasResourceRegions(
  bounds: ClaimDetailBounds,
  regions: readonly WorldMapRegion[],
) {
  return regions
    .filter(
      (region) =>
        (region.active ?? region.chunks > 0) &&
        bounds.maxX >= region.x * SMALL_CELLS_PER_CHUNK &&
        bounds.minX < (region.x + region.width) * SMALL_CELLS_PER_CHUNK &&
        bounds.maxZ >= region.z * SMALL_CELLS_PER_CHUNK &&
        bounds.minZ < (region.z + region.height) * SMALL_CELLS_PER_CHUNK,
    )
    .map(({ id }) => id)
    .sort((a, b) => a - b);
}

export type AtlasResourceColors = Readonly<Record<number, string>>;

export function normalizeAtlasResourceColor(value: unknown): string | undefined {
  if (typeof value !== "string") return;
  let hex = value.trim().replace(/^#/, "").toLowerCase();
  if (/^[\da-f]{3}$/.test(hex)) hex = [...hex].map((c) => c.repeat(2)).join("");
  if (/^[\da-f]{6}$/.test(hex)) return `#${hex}`;
}

export function atlasResourceColor(id: number, custom?: AtlasResourceColors): string {
  if (custom?.[id]) return custom[id];
  const hash = Math.imul(id, 0x9e3779b9) >>> 0;
  const hue = (hash / 0x1_0000_0000) * 6;
  const chroma = 0.51; // HSL: 85% saturation, 70% lightness
  const second = chroma * (1 - Math.abs((hue % 2) - 1));
  const [r, g, b] = [
    [chroma, second, 0],
    [second, chroma, 0],
    [0, chroma, second],
    [0, second, chroma],
    [second, 0, chroma],
    [chroma, 0, second],
  ][Math.floor(hue)]!;
  const hex = (value: number) =>
    Math.round((value + 0.445) * 255)
      .toString(16)
      .padStart(2, "0");
  return `#${hex(r!)}${hex(g!)}${hex(b!)}`;
}

export function atlasResourceTextColor(hex: string) {
  const linear = (offset: number) => {
    const channel = Number.parseInt(hex.slice(offset, offset + 2), 16) / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  };
  const luminance = 0.2126 * linear(1) + 0.7152 * linear(3) + 0.0722 * linear(5);
  return luminance > 0.21 ? "#17212b" : "#ffffff";
}

export function matchAtlasResource(resource: AtlasResourceType, search: string) {
  const terms = search.toLowerCase().split(/\s+/).filter(Boolean);
  const entry =
    `${resource.name} ${resource.tag} t${resource.tier} tier ${resource.tier}`.toLowerCase();
  return terms.every((term) => entry.includes(term));
}
