import { HEX_WIDTH } from "./claimBrush";
import type { PlanCell, PlanChange } from "./claimPlanner";

// From the top-right slant, clockwise. The diagonal neighbors depend on row parity.
export function buildingGeometry(cells: ReadonlyMap<string, PlanCell>) {
  const borders = new Map<string, number>();
  const labels = new Map<PlanChange, { x: number; y: number; width: number; name: string }>();
  const owner = (x: number, z: number) => cells.get(`${x},${z}`)?.building;
  for (const [key, cell] of cells) {
    const building = cell.building;
    if (!building?.value) continue;
    const comma = key.indexOf(",");
    const x = Number(key.slice(0, comma)),
      z = Number(key.slice(comma + 1)),
      odd = z & 1;

    const neighbors = [
      owner(x + odd, z - 1),
      owner(x + 1, z),
      owner(x + odd, z + 1),
      owner(x + odd - 1, z + 1),
      owner(x - 1, z),
      owner(x + odd - 1, z - 1),
    ];
    let mask = 0;
    for (let side = 0; side < neighbors.length; side++) {
      if (neighbors[side] !== building) mask |= 1 << side;
    }
    if (mask) borders.set(key, mask);
    // Fit a nameplate inside the widest visible run, including concave footprints.
    if (neighbors[4] === building) continue;
    let end = x + 1;
    while (owner(end, z) === building) end++;
    const width = (end - x) * HEX_WIDTH;
    const previous = labels.get(building);
    if (
      !previous ||
      width > previous.width ||
      (width === previous.width &&
        Math.abs(z - building.z) < Math.abs((previous.y - 20) / 30 - building.z))
    ) {
      labels.set(building, {
        x: ((x + end + odd) * HEX_WIDTH) / 2,
        y: z * 30 + 20,
        width,
        name: building.value,
      });
    }
  }
  return { borders, labels: Array.from(labels.values()) };
}
