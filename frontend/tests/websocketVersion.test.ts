import { expect, test } from "bun:test";
import { claimWebsocketReload } from "../app/utils/websocketVersion";

test("waits for a compatible website and only reloads once per build in a tab", () => {
  const values = new Map<string, string>();
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
  };
  const check = (build: string, protocol: string, required: string | null = "v2") =>
    claimWebsocketReload({ build, protocol }, "current", required, storage);

  expect(check("current", "v2")).toBe(false);
  expect(check("old-codec", "v1")).toBe(false);
  expect(check("new-codec", "v2")).toBe(true);
  expect(check("new-codec", "v2")).toBe(false);
  expect(check("rollback", "MessagePack")).toBe(true);
  expect(check("new-codec", "v2")).toBe(false);
  // A missing dynamic import can recover with any fresh website build.
  expect(check("old-codec", "v1", null)).toBe(true);
});
