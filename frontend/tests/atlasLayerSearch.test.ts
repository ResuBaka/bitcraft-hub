import { expect, test } from "bun:test";
import { atlasLayerOptions, searchAtlasLayers } from "../app/utils/atlasLayerSearch";
import { MAP_LAYERS } from "../app/utils/worldMapUrl";
import { CLAIM_DETAIL_KEYS } from "../app/utils/claimMapDetails";
import { MAP_BUILDING_GROUPS } from "../app/utils/mapBuildings";

const rows = atlasLayerOptions(
  [1, 2, 10, 12],
  [
    { id: -2, name: "Blue Spruce", tag: "Tree", tier: 1 },
    { id: 33, name: "Ancient Spruce", tag: "Tree", tier: 10 },
  ],
);
const labels = (query: string) => searchAtlasLayers(rows, query).map((row) => row.label);

test("the layer picker indexes every master switch, claim option and building group", () => {
  const keys = (kind: string) => rows.filter((row) => row.kind === kind).map((row) => row.key);
  expect(keys("layer").sort()).toEqual([...MAP_LAYERS].sort());
  expect(keys("detail")).toEqual([...CLAIM_DETAIL_KEYS]);
  expect(keys("building")).toEqual([...MAP_BUILDING_GROUPS]);
  expect(labels(" PaVinG ")).toEqual(["Paving / roads"]);
  expect(labels("regional BANK")).toEqual(["Claim regional banks"]);
  expect(labels("buildings craft")).toEqual(["Crafting stations"]);
  expect(labels("region names")).toEqual(["Region names"]);
  expect(labels("players")).toContain("Online players");
  expect(labels("players names")).toEqual(["Show player names"]);
  expect(labels("unobtainium")).toEqual([]);
});

test("tiers match exactly across resource names, tags and observed claim tiers", () => {
  expect(labels("t1")).toEqual(["Claim tier 1", "Blue Spruce"]);
  expect(labels("tier 10")).toEqual(["Claim tier 10", "Ancient Spruce"]);
  expect(labels("tier12 claim")).toEqual(["Claim tier 12"]);
  expect(labels(" T1  TREE spruce ")).toEqual(["Blue Spruce"]);
  expect(labels("resources tree")).toEqual(["Blue Spruce", "Ancient Spruce"]);
});
