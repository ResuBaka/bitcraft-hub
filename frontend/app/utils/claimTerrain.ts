export interface ClaimTerrain {
  // Row-major planner hexes. Zero means the atlas has no data at that hex.
  samples: number[];
  palette: [elevation: number, waterDepth: number][];
}

export interface ClaimSurroundings {
  margin: number;
  terrain?: ClaimTerrain;
  paving?: ReadonlyMap<number, string>;
}

// Background indices include the read-only margin; edit indices never do.
export function boardTerrain(
  terrain: ClaimTerrain,
  cols: number,
  rows: number,
  margin: number,
): ClaimTerrain {
  if (!margin) return terrain;
  const stride = cols + 2 * margin;
  const samples = new Array<number>(rows * cols);
  for (let z = 0; z < rows; z++) {
    const start = (z + margin) * stride + margin;
    for (let x = 0; x < cols; x++) samples[z * cols + x] = terrain.samples[start + x]!;
  }
  return { samples, palette: terrain.palette };
}
export function boardPaving(
  paving: Map<number, string>,
  cols: number,
  rows: number,
  margin: number,
) {
  if (!margin) return paving;
  const result = new Map<number, string>();
  const stride = cols + 2 * margin;
  for (const [i, material] of paving) {
    const x = (i % stride) - margin,
      z = Math.floor(i / stride) - margin;
    if (x >= 0 && x < cols && z >= 0 && z < rows) result.set(z * cols + x, material);
  }
  return result;
}

export const TERRAIN_COLORS = { Land: "#768657", Shallows: "#65abb5", Water: "#34678c" };

export function terrainAt(terrain: ClaimTerrain | undefined, index: number) {
  return terrain?.palette[(terrain.samples[index] ?? 0) - 1];
}

export function terrainKind(depth: number): keyof typeof TERRAIN_COLORS {
  return depth === 0 ? "Land" : depth < 5 ? "Shallows" : "Water";
}

export function terrainDescription(terrain: ClaimTerrain | undefined, index: number) {
  if (!terrain) return;
  const sample = terrainAt(terrain, index);
  if (!sample) return "Terrain unknown";
  const [height, depth] = sample;
  return [terrainKind(depth), `elevation ${height}`, depth > 0 && `water depth ${depth}`]
    .filter(Boolean)
    .join(" · ");
}
