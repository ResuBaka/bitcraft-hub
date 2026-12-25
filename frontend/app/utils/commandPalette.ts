import type { BuildingDescriptionsResponse } from "../types/BuildingDescriptionsResponse";
import type { ClaimResponse } from "../types/ClaimResponse";
import type { EmpireSummary } from "../types/EmpireSummary";
import type { ItemsAndCargoResponse } from "../types/ItemsAndCargoResponse";
import type { PlayersResponse } from "../types/PlayersResponse";
import type { HighlightedEntity } from "../stores/config";
import { regions } from "../consts/regions";
import { claimTabs, claimTabSlug } from "./claimTabs";
import { navigationItems } from "./navigation";
import { playerSections } from "./playerSections";

export const directories = ["Items & cargo", "Players", "Claims", "Empires", "Buildings"] as const;
export type Directory = (typeof directories)[number];
export type Scope = "All" | Directory | "Settings";
export type Setting = "settings" | "live" | "regions" | "grain" | "system" | "light" | "dark";
export type Command = {
  label: string;
  icon: string;
  keywords?: string;
  detail?: string;
  image?: { name: string; icon_asset_name: string };
} & ({ to: string; action?: never } | { action: Setting; to?: never });
export type CommandGroup = { label: string; items: Command[] };
export type DirectoryResults = Partial<Record<Directory, { items: Command[]; total: number }>>;

const catalogPaths: Record<Directory, string> = {
  "Items & cargo": "/items",
  Players: "/players",
  Claims: "/claims",
  Empires: "/empires",
  Buildings: "/buildings",
};

const pages: Command[] = [
  ...navigationItems.flatMap((page) => [page, ...(page.children ?? [])]),
  { label: "Item statistics", to: "/items/stats", icon: "i-lucide-chart-column", keywords: "stats inventory cargo" },
  { label: "Paving preview", to: "/paving-preview", icon: "i-lucide-grid-2x2", keywords: "tiles palette" },
];

const settings: Command[] = [
  { action: "settings", label: "Open settings", icon: "i-lucide-settings", keywords: "preferences highlights favorites" },
  { action: "live", label: "Live updates", icon: "i-lucide-radio", keywords: "websocket connection real time" },
  { action: "regions", label: "Show region numbers", icon: "i-lucide-map-pin", keywords: "display region names" },
  { action: "grain", label: "Background grain", icon: "i-lucide-blend", keywords: "texture display" },
  { action: "light", label: "Light mode", icon: "i-lucide-sun", keywords: "theme appearance" },
  { action: "dark", label: "Dark mode", icon: "i-lucide-moon", keywords: "theme appearance" },
  { action: "system", label: "Use system theme", icon: "i-lucide-monitor", keywords: "mode appearance automatic" },
];

const prefixes: Record<string, Scope> = {
  item: "Items & cargo", cargo: "Items & cargo", player: "Players", claim: "Claims",
  empire: "Empires", building: "Buildings", setting: "Settings",
};

export function commandQuery(input: string, filter: Scope = "All") {
  const text = input.trim();
  const colon = text.indexOf(":");
  if (colon > 0) {
    const prefix = text.slice(0, colon).toLowerCase().replace(/s$/, "");
    if (Object.hasOwn(prefixes, prefix)) {
      return { scope: prefixes[prefix]!, term: text.slice(colon + 1).trimStart(), prefix };
    }
  }
  return { scope: filter, term: text };
}
export type CommandQuery = ReturnType<typeof commandQuery>;

function rank(item: Command, term: string) {
  const name = item.label.toLowerCase();
  if (name === term) return 0;
  // A complete word ("Auric Ore") beats an unrelated prefix ("Oreo").
  if (` ${name} `.includes(` ${term} `)) return 1;
  if (name.startsWith(term)) return 2;
  if (name.includes(term)) return 3;
  return 4;
}

function matching(items: Command[], term: string, category = "") {
  if (!term) return items;
  const words = term.split(/\s+/);
  return items.filter((item) => {
    const text = `${category} ${item.label} ${item.keywords ?? ""}`.toLowerCase();
    return words.every((word) => text.includes(word));
  });
}

export function sectionCommands(path: string): CommandGroup | undefined {
  const match = /^\/(claims|players)\/\d+(?=\/|$)/.exec(path);
  if (!match) return;
  const link = (slug: string) => slug ? `${match[0]}/${slug}` : match[0];
  if (match[1] === "players") {
    return {
      label: "This player",
      items: playerSections.map(({ label, icon, slug }) => ({ label, icon, to: link(slug) })),
    };
  }
  return {
    label: "This claim",
    items: claimTabs.map(({ label, value }) => ({
      label,
      icon: "i-lucide-flag",
      to: link(claimTabSlug(value)),
    })),
  };
}

// Keep server-side fuzzy matches, but put exact names before partial matches
// across directories, regardless of which request completed first.
export function commandGroups(
  { scope, term, prefix }: CommandQuery,
  players: readonly HighlightedEntity[],
  claims: readonly HighlightedEntity[],
  results: DirectoryResults,
  sections?: CommandGroup,
): CommandGroup[] {
  const search = term.toLowerCase();
  const compare = (a: Command, b: Command) => rank(a, search) - rank(b, search);
  const groups: CommandGroup[] = [];
  const highlights: Command[] = [];
  for (const [kind, entries, icon] of [
    ["Players", players, "i-lucide-user"],
    ["Claims", claims, "i-lucide-flag"],
  ] as const) {
    if (scope !== "All" && scope !== kind) continue;
    for (const { id, name } of entries) {
      if (!/^\d+$/.test(id)) continue;
      highlights.push({ label: name, icon, to: `/${kind.toLowerCase()}/${id}`, detail: kind.slice(0, -1), keywords: id });
    }
  }
  const saved = matching(highlights, search).sort(compare).slice(0, 6);
  const savedPaths = new Set(saved.map((item) => item.to));
  groups.push({ label: "Highlights", items: saved });
  if (scope === "All") {
    groups.push({ label: "Pages", items: matching(pages, search) });
    if (sections && search) {
      const items = matching(sections.items, search).filter((row) => !savedPaths.has(row.to));
      groups.push({ label: sections.label, items });
    }
  }
  if (scope === "All" || scope === "Settings") {
    groups.push({ label: "Settings", items: matching(settings, search, "settings") });
  }
  if (search) {
    for (const group of groups) group.items.sort(compare);
  }
  for (const kind of directories) {
    if (scope !== "All" && scope !== kind) continue;
    const result = results[kind];
    if (!result) continue;
    const items = result.items.filter((row) => !savedPaths.has(row.to)).sort(compare);
    if (result.total > result.items.length && prefix !== "item" && prefix !== "cargo") {
      const to = `${catalogPaths[kind]}?search=${encodeURIComponent(term)}`;
      if (!items.some((row) => row.to === to)) {
        items.push({
          to,
          label: `View all ${kind.toLowerCase()}`,
          icon: "i-lucide-arrow-right",
          detail: `${result.total.toLocaleString()} matches`,
        });
      }
    }
    if (items.length) groups.push({ label: kind, items });
  }
  const visible = groups.filter((group) => group.items.length > 0);
  if (search) visible.sort((a, b) => compare(a.items[0]!, b.items[0]!));
  return visible;
}

export function itemCommands({ items }: ItemsAndCargoResponse, prefix?: string): Command[] {
  return items
    .filter(({ type }) => prefix !== "cargo" && prefix !== "item" || type.toLowerCase() === prefix)
    .map(({ type, id, name, tier, rarity, icon_asset_name }) => ({
      label: name,
      to: `/items/${type}/${id}`,
      icon: type === "Cargo" ? "i-lucide-package" : "i-lucide-box",
      image: { name, icon_asset_name },
      detail: [type, tier > 0 && `T${tier}`, rarity].filter(Boolean).join(" · "),
    }));
}

export function playerCommands({ players }: PlayersResponse): Command[] {
  return players.map(({ entity_id, username, signed_in }) => ({
    label: username,
    to: `/players/${entity_id}`,
    icon: "i-lucide-user",
    detail: signed_in ? "Online" : "Offline",
  }));
}

export function claimCommands({ claims }: ClaimResponse, showNumbers: boolean): Command[] {
  return claims.map(({ entity_id, name, region, tier }) => ({
    label: name,
    to: `/claims/${entity_id}`,
    icon: "i-lucide-flag",
    detail: [
      tier && `T${tier}`,
      (!showNumbers && regions[region as keyof typeof regions]) || `Region ${region}`,
    ].filter(Boolean).join(" · "),
  }));
}

export function empireCommands(empires: EmpireSummary[]): Command[] {
  return empires.map(({ id, name, capital_name }) => ({
    label: name,
    to: `/empires/${id}`,
    icon: "i-lucide-crown",
    detail: capital_name ?? undefined,
    keywords: capital_name ?? undefined,
  }));
}

export function buildingCommands({ buildings }: BuildingDescriptionsResponse): Command[] {
  // The catalog returns descriptions. /buildings/:id expects a placed building.
  const names = new Set<string>();
  const items: Command[] = [];
  for (const { name, icon_asset_name } of buildings) {
    if (names.has(name)) continue;
    names.add(name);
    items.push({
      label: name,
      to: `/buildings?search=${encodeURIComponent(name)}`,
      icon: "i-lucide-building-2",
      image: { name, icon_asset_name },
      detail: "Building catalog",
    });
  }
  return items;
}

export function searchEmpires(items: Command[], term: string) {
  const search = term.toLowerCase();
  // Use the same name + capital substring match as /empires?search=.
  return items.filter((item) => `${item.label} ${item.keywords ?? ""}`.toLowerCase().includes(search))
    .sort((a, b) => rank(a, search) - rank(b, search));
}
