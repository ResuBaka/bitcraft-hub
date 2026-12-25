import { expect, test } from "bun:test";
import { claimMarkerCellSize, createClaimMarkers } from "../app/utils/atlasClaimMarkers";
import { smallHexCenter } from "../app/utils/worldMap";

const common = { x: 100, z: 101, region: 7, tiles: 20, members: 3, name: "Settlement" };
const lower = { ...common, id: "4", tier: 3 };
const higher = { ...common, id: "3", tier: 8, x: 101 };
const tie = { ...higher, id: "2", x: 102 };
const remote = { ...lower, id: "5", x: 600, region: 8 };
const markers = createClaimMarkers([lower, higher, remote, tie]);

test("crowded cells prefer higher tiers with stable ties, after applying filters", () => {
  const size = claimMarkerCellSize(64, 1);
  const ids = (disabled: number[], tiers?: Set<number>, selected?: string) =>
    markers.candidates(size, new Set(disabled), tiers, selected).map((feature) => feature.getId());
  expect(ids([])).toEqual(["2", "5"]);
  expect(ids([8])).toEqual(["2"]);
  expect(ids([], new Set([3]))).toEqual(["4", "5"]);
  expect(ids([], new Set())).toEqual([]);
  expect(ids([], undefined, lower.id)).toContain(lower.id);
  expect(ids([7], undefined, lower.id)).toEqual(["5"]);
  expect(markers.find(lower.id)).toBe(lower);
});

test("zooming in restores individual flags on their original staggered coordinates", () => {
  expect(claimMarkerCellSize(65, 1)).toEqual(claimMarkerCellSize(64, 1));
  expect(claimMarkerCellSize(100, 1.5)).toBeGreaterThan(claimMarkerCellSize(100, 1));
  const size = claimMarkerCellSize(4, 1);
  const features = markers.candidates(size, new Set());
  expect(features).toHaveLength(4);
  expect(features.map((f) => f.get("rank"))).toEqual([0, 1, 2, 3]);
  expect(features[2]!.getFlatCoordinates()).toEqual(smallHexCenter(lower.x, lower.z));
});
