import type { AtlasResourceType } from "./atlasResources";
import {
  CLAIM_BUILDING_KINDS,
  CLAIM_BUILDING_STYLES,
  type ClaimDetailKey,
} from "./claimMapDetails";
import { MAP_BUILDING_GROUPS, MAP_BUILDING_STYLES, type MapBuildingGroup } from "./mapBuildings";
import type { MapUrlState } from "./worldMapUrl";

const layerLabels = {
  terrain: "Terrain",
  players: "Online players",
  roads: "Paving / roads",
  claims: "Claims",
  buildings: "Buildings",
  resources: "Resources",
} satisfies Record<keyof MapUrlState["layers"], string>;

const displayLabels = {
  showGrid: "Region grid",
  showRegionNumbers: "Region numbers",
  showRegionNames: "Region names",
  showPlayerNames: "Show player names",
  showResourceIcons: "Show resource icons",
};

type Toggle =
  | { kind: "layer"; key: keyof typeof layerLabels }
  | { kind: "detail"; key: ClaimDetailKey }
  | { kind: "tier"; key: number }
  | { kind: "building"; key: MapBuildingGroup }
  | { kind: "display"; key: keyof typeof displayLabels }
  | { kind: "resource"; key: number };

export type AtlasLayerOption = Toggle & {
  section: string;
  label: string;
  tier?: number;
  badge?: string;
  color?: string;
  search: string;
};

// Build the searchable text once per catalog/tier change. Selection and
// visibility are separate, so checking a result never moves it under the cursor.
export function atlasLayerOptions(tiers: number[], resources: AtlasResourceType[]) {
  const rows: AtlasLayerOption[] = [];
  function add(
    toggle: Toggle,
    section: string,
    style: { label: string; badge?: string; color?: string },
    extra = "",
    tier?: number,
  ) {
    const level = tier === undefined ? "" : `tier ${tier}`;
    const search = `${style.label} ${section} ${extra} ${level}`.toLowerCase();
    rows.push({ ...toggle, section, ...style, search, tier });
  }
  for (const key of Object.keys(layerLabels) as (keyof typeof layerLabels)[]) {
    add({ kind: "layer", key }, "Layers", { label: layerLabels[key] });
  }
  add({ kind: "detail", key: "border" }, "Claim details", { label: "Claim borders" }, "claims");
  for (const key of CLAIM_BUILDING_KINDS) {
    add({ kind: "detail", key }, "Claim details", CLAIM_BUILDING_STYLES[key], "claims");
  }
  for (const key of tiers) {
    add({ kind: "tier", key }, "Claim tiers", { label: `Claim tier ${key}` }, "claims", key);
  }
  for (const key of MAP_BUILDING_GROUPS) {
    add({ kind: "building", key }, "Buildings", MAP_BUILDING_STYLES[key]);
  }
  for (const key of Object.keys(displayLabels) as (keyof typeof displayLabels)[]) {
    const parent =
      key === "showPlayerNames" ? "players" : key === "showResourceIcons" ? "resources" : "regions";
    add({ kind: "display", key }, "Map display", { label: displayLabels[key] }, parent);
  }
  for (const { id, name, tag, tier } of resources) {
    add({ kind: "resource", key: id }, "Resources", { label: name }, tag, tier);
  }
  return rows;
}

export function searchAtlasLayers(rows: AtlasLayerOption[], query: string) {
  const terms = query
    .toLowerCase()
    .trim()
    .replace(/\btier\s*(\d+)\b/g, "t$1")
    .split(/\s+/);
  const tier = terms.find((term) => /^t\d+$/.test(term));
  const words = terms.filter((term) => term !== tier);
  const level = tier ? Number(tier.slice(1)) : undefined;
  return rows.filter(
    (row) =>
      (level === undefined || row.tier === level) &&
      words.every((word) => row.search.includes(word)),
  );
}
