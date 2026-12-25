import { expect, test } from "bun:test";
import { websocketReconnect } from "../app/utils/websocketReconnect";

test("the API socket keeps retrying through long deployments with bounded backoff", () => {
  expect(websocketReconnect.retries).toBe(-1);
  for (const [attempt, ceiling] of [
    [1, 1000],
    [2, 2000],
    [3, 4000],
    [4, 8000],
    [5, 15000],
    [10000, 15000],
  ] as const) {
    const delay = websocketReconnect.delay(attempt);
    expect(delay).toBeGreaterThanOrEqual(ceiling * 0.75);
    expect(delay).toBeLessThanOrEqual(ceiling);
  }
});
