export type MeasurementPoint = [x: number, z: number];

// BitCraftPublic Parameters_Params.asset: rpWalkSpeed.
export const ATLAS_WALK_SPEED = 9;

export type AtlasRoute =
  | { status: "found"; points: MeasurementPoint[]; distance: number; seconds: number }
  | { status: "outsideTerrain" | "blockedEndpoint" | "noRoute" | "searchLimit" };

export type AtlasLegResult = AtlasRoute | { status: "unavailable" | "busy" | "error" };

export function atlasMeasurementLegs(points: MeasurementPoint[]) {
  return points.slice(1).map((end, index) => {
    const start = points[index]!;
    return { start, end, distance: measureAtlasDistance(start, end) };
  });
}

export function summarizeAtlasMeasurement(
  legs: ReturnType<typeof atlasMeasurementLegs>,
  results: AtlasLegResult[],
) {
  let distance = 0;
  let routedDistance = 0;
  let routedLegs = 0;
  let seconds = 0;
  for (const [index, leg] of legs.entries()) {
    const result = results[index];
    distance += leg.distance;
    if (result?.status === "found") {
      routedDistance += result.distance;
      seconds += result.seconds;
      routedLegs++;
    } else {
      seconds += leg.distance / ATLAS_WALK_SPEED;
    }
  }
  return { distance, routedDistance, seconds, routedLegs };
}

export function measureAtlasDistance(start: MeasurementPoint, end: MeasurementPoint) {
  // The atlas uses BitCraft's Cartesian world coordinates in meters.
  return Math.hypot(end[0] - start[0], end[1] - start[1]);
}

export function estimateAtlasTravelTime(distance: number, metersPerSecond: number) {
  if (!Number.isFinite(metersPerSecond) || metersPerSecond <= 0) return;
  return formatAtlasTravelTime(distance / metersPerSecond);
}

export function formatAtlasTravelTime(duration: number) {
  const seconds = Math.ceil(duration);
  if (!Number.isSafeInteger(seconds) || seconds < 0) return;
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const remainder = seconds % 60;
  if (hours) return `${hours} h ${minutes} min`;
  if (minutes) return `${minutes} min ${remainder} s`;
  return `${remainder} s`;
}
