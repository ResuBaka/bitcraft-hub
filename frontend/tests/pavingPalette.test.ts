import { expect, test } from "bun:test";
import { parsePavingPalette } from "../app/utils/pavingPalette";

test("paving palettes round-trip by tile ID and normalize hex colors", () => {
  const palette = parsePavingPalette('{"1666976675":"#889da0","-42":"#ffffff"}');
  expect(palette).toEqual({ 1666976675: "#889DA0", [-42]: "#FFFFFF" });
  expect(parsePavingPalette(JSON.stringify(palette))).toEqual(palette);
});

test("paving palette import rejects invalid colors, IDs, and document shapes", () => {
  for (const value of [
    "[]",
    "null",
    '{"1":"red"}',
    '{"1":"#abc"}',
    '{"01":"#AABBCC"}',
    '{"2147483648":"#FFFFFF"}',
    '{"__proto__":"#FFFFFF"}',
  ]) {
    expect(() => parsePavingPalette(value)).toThrow();
  }
});
