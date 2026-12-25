import RenderFeature from "ol/render/Feature.js";
import { compareClaimMarkerPriority, smallHexCenter, type WorldMapClaim } from "./worldMap";

// Wide-view badges have 16 CSS pixels of padding on each side. In a cell
// smaller than that footprint, at most one flag can be drawn. Anchor cells
// to world space and halve them on zoom so panning never changes the winners.
export function claimMarkerCellSize(resolution: number, iconScale: number) {
  return resolution >= 48 ? 2 ** Math.floor(Math.log2(32 * iconScale * resolution)) : 0;
}

export function createClaimMarkers(claims: WorldMapClaim[]) {
  const sorted = claims.toSorted(compareClaimMarkerPriority);
  const markers = sorted.map(
    (claim, rank) =>
      new RenderFeature(
        "Point",
        smallHexCenter(claim.x, claim.z),
        [],
        2,
        { claim, rank },
        claim.id,
      ),
  );
  // Keep the full list for shared links and selection even when the flag is
  // hidden by a higher tier. OpenLayers still handles collisions between
  // neighboring cells, resource counts and the other labels.
  function candidates(
    cellSize: number,
    disabled: ReadonlySet<number>,
    tiers?: ReadonlySet<number>,
    selected?: string,
  ) {
    if (!cellSize) return markers;
    const occupied = new Set<number>();
    return markers.filter((marker, rank) => {
      const claim = sorted[rank]!;
      if (disabled.has(claim.region) || (tiers && !tiers.has(claim.tier))) return false;
      const [x, z] = marker.getFlatCoordinates();
      const cell = Math.floor(z! / cellSize) * 65536 + Math.floor(x! / cellSize);
      if (occupied.has(cell)) return claim.id === selected;
      occupied.add(cell);
      return true;
    });
  }
  return { candidates, find: (id: string) => claims.find((claim) => claim.id === id) };
}
