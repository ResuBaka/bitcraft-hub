import { expect, test } from "bun:test";
import { recoveredRegions, regionUnavailable } from "../app/utils/regionStatus";

test("a region stays stale until its replacement snapshot is ready", () => {
  const offline = { disconnected: [7, 12], syncing: [] };
  const syncing = { disconnected: [7], syncing: [12] };
  const ready = { disconnected: [7], syncing: [] };
  expect(regionUnavailable(offline, 12)).toBe(true);
  expect(regionUnavailable(syncing, 12)).toBe(true);
  expect(recoveredRegions(offline, syncing)).toEqual([]);
  expect(recoveredRegions(syncing, ready)).toEqual([12]);
  expect(regionUnavailable(ready, 12)).toBe(false);
  expect(regionUnavailable(ready, 7)).toBe(true);
  expect(regionUnavailable(ready, 15)).toBe(false);
});

test("unknown player regions pause alerts during an outage, including a failed resync", () => {
  const syncing = { disconnected: [], syncing: [12] };
  const failed = { disconnected: [12], syncing: [] };
  expect(recoveredRegions(syncing, failed)).toEqual([]);
  expect(regionUnavailable(failed)).toBe(true);
  expect(regionUnavailable({ disconnected: [], syncing: [] })).toBe(false);
});
