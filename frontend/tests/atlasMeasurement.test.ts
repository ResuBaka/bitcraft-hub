import { expect, test } from "bun:test";
import {
  atlasMeasurementLegs,
  estimateAtlasTravelTime,
  measureAtlasDistance,
  summarizeAtlasMeasurement,
} from "../app/utils/atlasMeasurement";

test("the ruler measures straight-line world distance regardless of direction", () => {
  expect(measureAtlasDistance([100, 200], [400, 600])).toBe(500);
  expect(measureAtlasDistance([400, 600], [100, 200])).toBe(500);
  expect(measureAtlasDistance([100, 200], [100, 200])).toBe(0);
});

test("travel time uses the selected speed and handles invalid inputs", () => {
  expect(estimateAtlasTravelTime(500, 5)).toBe("1 min 40 s");
  expect(estimateAtlasTravelTime(500, 10)).toBe("50 s");
  expect(estimateAtlasTravelTime(18_500, 5)).toBe("1 h 1 min");
  expect(estimateAtlasTravelTime(1, 5)).toBe("1 s");
  expect(estimateAtlasTravelTime(500, 0)).toBeUndefined();
  expect(estimateAtlasTravelTime(500, NaN)).toBeUndefined();
});

test("waypoint totals follow the clicked order and estimate missing legs separately", () => {
  const legs = atlasMeasurementLegs([
    [0, 0],
    [300, 0],
    [300, 450],
    [390, 450],
  ]);
  expect(
    summarizeAtlasMeasurement(legs, [
      { status: "found", points: [], distance: 360, seconds: 25 },
      { status: "noRoute" },
    ]),
  ).toEqual({ distance: 840, routedDistance: 360, routedLegs: 1, seconds: 85 });
});
