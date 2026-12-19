import type { RegionStatus } from "../types/RegionStatus";

// Activity from an older server may lack a region. When an outage is known,
// avoid raising a live alert until the character can be placed.
export function regionUnavailable(status: RegionStatus, region?: number | null) {
  if (!region) return status.disconnected.length + status.syncing.length > 0;
  return status.disconnected.includes(region) || status.syncing.includes(region);
}

export function recoveredRegions(previous: RegionStatus, current: RegionStatus) {
  return [...previous.disconnected, ...previous.syncing].filter(
    (region) => !regionUnavailable(current, region),
  );
}
