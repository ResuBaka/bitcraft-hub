export const claimTabs = [
  { value: "members", label: "Members" },
  { value: "marketplace", label: "Marketplace" },
  { value: "player_items", label: "Member items" },
  { value: "player_offline_items", label: "Member Offline items" },
  { value: "player_tools", label: "Member tools" },
  { value: "player_offline_tools", label: "Member Offline tools" },
  { value: "building_items", label: "Building items" },
  { value: "buildings", label: "Buildings" },
  { value: "crafting", label: "Crafting" },
  { value: "leaderboards", label: "Leaderboards" },
  { value: "xp_history", label: "XP history" },
  { value: "upgrades", label: "Upgrades" },
  { value: "inventory_changelogs", label: "Inventory changes" },
  { value: "traveler_tasks", label: "Traveler tasks" },
  { value: "events", label: "Events" },
] as const;

export type ClaimTab = (typeof claimTabs)[number]["value"];

export function claimTabSlug(tab: ClaimTab): string {
  return tab === "members" ? "" : tab.replaceAll("_", "-");
}

export function getClaimTab(slug: string | string[] | undefined): ClaimTab | undefined {
  return claimTabs.find(({ value }) => claimTabSlug(value) === (slug ?? ""))?.value;
}

export function getLegacyClaimTab(query: unknown): ClaimTab | undefined {
  return claimTabs.find(({ value }) => value === query)?.value;
}
