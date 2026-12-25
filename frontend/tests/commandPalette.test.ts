import { expect, test } from "bun:test";
import type { BuildingDescriptionsResponse } from "../app/types/BuildingDescriptionsResponse";
import type { ClaimResponse } from "../app/types/ClaimResponse";
import type { EmpireSummary } from "../app/types/EmpireSummary";
import type { ItemsAndCargoResponse } from "../app/types/ItemsAndCargoResponse";
import type { PlayersResponse } from "../app/types/PlayersResponse";
import {
  buildingCommands, claimCommands, commandGroups, commandQuery, empireCommands,
  itemCommands, playerCommands, searchEmpires, sectionCommands, type DirectoryResults,
} from "../app/utils/commandPalette";
import { navigationItems } from "../app/utils/navigation";

function matches(input: string, results: DirectoryResults = {}) {
  return commandGroups(commandQuery(input), [], [], results).flatMap((group) => group.items);
}

test("the palette includes all header destinations, nested tools and searchable settings", () => {
  const links = matches("").map((item) => item.to);
  for (const page of navigationItems) {
    expect(links).toContain(page.to);
    for (const child of page.children ?? []) expect(links).toContain(child.to);
  }
  expect(matches("  REROLL gear ")[0]?.to).toBe("/tools/reroll-planner");
  expect(matches("cargo stats")[0]?.to).toBe("/items/stats");
  expect(matches("websocket")[0]?.action).toBe("live");
  expect(matches("region names")[0]?.action).toBe("regions");
  expect(matches("texture")[0]?.action).toBe("grain");
  expect(matches("settings: theme").map((item) => item.action).sort()).toEqual(["dark", "light", "system"]);
  expect(matches("settings")[0]?.action).toBe("settings");
  expect(matches("settings: claims")).toEqual([]);
});

test("a typed scope overrides a selected filter without stripping arbitrary colons", () => {
  expect(commandQuery("  Claims:  Grand Capital ", "Players")).toEqual({
    scope: "Claims", term: "Grand Capital", prefix: "claim",
  });
  expect(commandQuery("player:Alice").scope).toBe("Players");
  expect(commandQuery("empire:").scope).toBe("Empires");
  expect(commandQuery("building: shop").scope).toBe("Buildings");
  expect(commandQuery(" A:B ", "Claims")).toEqual({ scope: "Claims", term: "A:B" });
  expect(commandQuery("constructor:x").scope).toBe("All");
});

test("claim tabs and player sections are scoped to the current detail page", () => {
  const claim = sectionCommands("/claims/504403158654886948/building-items");
  const player = sectionCommands("/players/504403158684521827");
  expect(commandGroups(commandQuery("crafting"), [], [], {}, claim)[0]?.items[0]?.to)
    .toBe("/claims/504403158654886948/crafting");
  expect(commandGroups(commandQuery("xp history"), [], [], {}, player)[0]?.items[0]?.to)
    .toBe("/players/504403158684521827/xp-history");
  expect(commandGroups(commandQuery("members"), [], [], {}, claim)[0]?.items[0]?.to)
    .toBe("/claims/504403158654886948");
  expect(commandGroups(commandQuery("players:members"), [], [], {}, claim)).toEqual([]);
  expect(sectionCommands("/claims")).toBeUndefined();
  expect(sectionCommands("/items/Item/123")).toBeUndefined();
});

test("items and cargo can share a numeric ID and still have distinct routes and filters", () => {
  const ore = { id: 22, tier: 3, rarity: "Rare", icon_asset_name: "Ore" };
  const page = { items: [
    { ...ore, type: "Item", name: "Auric Ore" },
    { ...ore, type: "Cargo", name: "Auric Ore Chunk" },
  ] } as ItemsAndCargoResponse;
  expect(itemCommands(page).map((item) => item.to)).toEqual(["/items/Item/22", "/items/Cargo/22"]);
  expect(itemCommands(page, commandQuery("cargo: ore").prefix).map((item) => item.to)).toEqual(["/items/Cargo/22"]);
  expect(itemCommands(page, commandQuery("items: ore").prefix).map((item) => item.to)).toEqual(["/items/Item/22"]);
  expect(itemCommands(page)[1]?.detail).toBe("Cargo · T3 · Rare");
});

test("exact and whole-word matches beat prefixes and fuzzy results across directories", () => {
  const results: DirectoryResults = {
    Players: { items: [{ label: "Oreo", to: "/players/1", icon: "" }], total: 1 },
    "Items & cargo": { items: [{ label: "Auric Ore", to: "/items/Item/2", icon: "" }], total: 50 },
    Claims: { items: [
      { label: "Oar", to: "/claims/4", icon: "" },
      { label: "Ore", to: "/claims/3", icon: "" },
    ], total: 2 },
  };
  expect(matches("ore", results).map((item) => item.to)).toEqual([
    "/claims/3", "/claims/4", "/items/Item/2", "/items?search=ore", "/players/1",
  ]);
  expect(matches("players:ore", results).map((item) => item.to)).toEqual(["/players/1"]);
  expect(results.Claims?.items[0]?.label).toBe("Oar");
});

test("highlighted matches keep exact IDs, skip duplicate remote hits and respect the scope", () => {
  const id = 1297036693051002041n;
  const players = playerCommands({ players: [{ entity_id: id, username: "Alice", signed_in: true }] } as PlayersResponse);
  const claims = { claims: [{ entity_id: id + 1n, name: "Alice's den", region: 7, tier: 3 }] } as ClaimResponse;
  const saved = [{ name: "Alice", id: String(id) }, { name: "Alice", id: "../unsafe" }];
  const results = {
    Players: { items: players, total: 1 },
    Claims: { items: claimCommands(claims, false), total: 1 },
  };
  expect(players[0]?.to).toBe("/players/1297036693051002041");
  expect(results.Claims.items[0]?.detail).toBe("T3 · Virexal");
  expect(claimCommands(claims, true)[0]?.detail).toBe("T3 · Region 7");
  const groups = commandGroups(commandQuery("Alice"), saved, [], results);
  expect(groups.map((group) => group.label)).toEqual(["Highlights", "Claims"]);
  expect(groups.flatMap((group) => group.items.map((row) => row.to))).toEqual([
    "/players/1297036693051002041", "/claims/1297036693051002042",
  ]);
  expect(commandGroups(commandQuery("Alice", "Claims"), saved, [], results)).toEqual([groups[1]!]);
  expect(commandGroups(commandQuery(String(id)), saved, [], {})[0]?.items[0]?.label).toBe("Alice");
});

test("empire capitals and building descriptions lead to their actual destinations", () => {
  const empires = empireCommands([
    { name: "Test", id: "9223372036854775807", capital_name: "Grand Capital" },
    { name: "Other", id: "2", capital_name: null },
  ] as EmpireSummary[]);
  expect(searchEmpires(empires, "capital").map((item) => item.to)).toEqual(["/empires/9223372036854775807"]);
  const building = { name: "A & B #2", icon_asset_name: "Shop" };
  const rows = buildingCommands({ buildings: [building, building] } as BuildingDescriptionsResponse);
  expect(rows.map((item) => item.to)).toEqual(["/buildings?search=A%20%26%20B%20%232"]);
  const results = { Buildings: { items: rows, total: 8 } };
  expect(matches("building: A & B", results).at(-1)?.to).toBe("/buildings?search=A%20%26%20B");
  expect(matches("building: A & B #2", results)).toHaveLength(1);
});
