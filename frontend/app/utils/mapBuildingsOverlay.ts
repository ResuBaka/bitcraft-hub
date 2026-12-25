import Feature from "ol/Feature.js";
import type OlMap from "ol/Map.js";
import { buffer, getHeight, getWidth } from "ol/extent.js";
import MultiPoint from "ol/geom/MultiPoint.js";
import VectorLayer from "ol/layer/Vector.js";
import VectorSource from "ol/source/Vector.js";
import { Circle as CircleStyle, Fill, Stroke, Style, Text } from "ol/style.js";
import { ATLAS_LABEL_GROUP, type AtlasMarkerScale } from "./atlasMarkerScale";
import {
  claimDetailBounds,
  containsClaimBounds,
  panRefreshBounds,
  type ClaimDetailBounds,
} from "./claimMapDetails";
import {
  MAP_BUILDING_MAX_RESOLUTION,
  MAP_BUILDING_STYLES,
  type MapBuilding,
  type MapBuildingGroup,
  type MapBuildingsResponse,
} from "./mapBuildings";
import { smallHexCenter } from "./worldMap";

type Query = ClaimDetailBounds & { groups: string; regions?: string };
export type MapBuildingsStatus = "idle" | "zoom" | "loading" | "ready" | "truncated" | "error";

// Buildings have no individual click action. Build a single drawing instruction
// per group and tier, leaving OpenLayers to clip and declutter each point.
function buildingFeatures(markers: MapBuilding[]) {
  const batches = new Map<
    string,
    {
      building: Pick<MapBuilding, "group" | "tier">;
      points: [number, number][];
    }
  >();
  for (const { group, tier, x, z } of markers) {
    const key = `${group}:${tier}`;
    let batch = batches.get(key);
    if (!batch) {
      batch = { building: { group, tier }, points: [] };
      batches.set(key, batch);
    }
    batch.points.push(smallHexCenter(x, z));
  }
  return Array.from(
    batches.values(),
    ({ building, points }) => new Feature({ geometry: new MultiPoint(points), building }),
  );
}

export function createMapBuildingsOverlay(
  map: OlMap,
  signal: AbortSignal,
  enabledGroups: () => readonly MapBuildingGroup[],
  setStatus: (status: MapBuildingsStatus) => void,
  fetchBuildings: (query: Query, signal: AbortSignal) => Promise<MapBuildingsResponse>,
  regionScope: () => string | undefined = () => undefined,
  markerScale?: AtlasMarkerScale,
) {
  const source = new VectorSource<Feature<MultiPoint>>({ wrapX: false });
  const styles = new Map<string, Style>();
  let groups = new Set<MapBuildingGroup>();
  let currentGroupKey = "";
  let currentRegions: string | undefined;
  const layer = new VectorLayer({
    source,
    visible: false,
    maxResolution: MAP_BUILDING_MAX_RESOLUTION,
    declutter: ATLAS_LABEL_GROUP,
    updateWhileAnimating: true,
    updateWhileInteracting: true,
    renderOrder: (a, b) => (b.get("building").tier ?? 0) - (a.get("building").tier ?? 0),
    style: (feature, resolution) => {
      const { group, tier } = feature.get("building") as Pick<MapBuilding, "group" | "tier">;
      if (!groups.has(group)) return;
      const { badge, color } = MAP_BUILDING_STYLES[group];
      // Give dense settlements a footprint before there is room for lettering.
      const compact = resolution >= 1.25;
      const label = tier === undefined ? badge : `${badge} T${tier}`;
      // Give tier labels a collision buffer until the paving is large
      // enough to accommodate individual badges.
      const outlined = resolution >= 0.32;
      const fontSize = outlined ? 10 : 11;
      const key = compact ? `${badge}:dot` : `${label}:${fontSize}`;
      let style = styles.get(key);
      if (!style) {
        style = compact
          ? new Style({
              image: new CircleStyle({
                radius: 2.5,
                fill: new Fill({ color }),
                stroke: new Stroke({ color: "#102531", width: 1.25 }),
              }),
            })
          : new Style({
              text: new Text({
                text: label,
                font: `700 ${fontSize}px system-ui, sans-serif`,
                padding: outlined ? [9, 10, 9, 10] : [2, 3, 2, 3],
                fill: new Fill({ color }),
                stroke: outlined ? new Stroke({ color: "#0d202c", width: 3.5 }) : undefined,
                backgroundFill: outlined ? undefined : new Fill({ color: "#152b37" }),
                backgroundStroke: outlined ? undefined : new Stroke({ color, width: 1 }),
              }),
            });
        styles.set(key, style);
      }
      return markerScale?.apply(style) ?? style;
    },
  });
  markerScale?.track(layer);
  map.getLayers().insertAt(map.getLayers().getLength() - 1, layer);
  const view = map.getView();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let pending: AbortController | undefined;
  let nextRequestAt = 0;
  let cached: { query: Query; expires: number; truncated: boolean } | undefined;

  function schedule() {
    if (currentGroupKey && !signal.aborted && timer === undefined) {
      timer = setTimeout(
        () => {
          timer = undefined;
          refresh();
        },
        Math.max(32, nextRequestAt - Date.now()),
      );
    }
  }

  function refresh() {
    if (signal.aborted) return;
    const regions = regionScope();
    if (regions !== currentRegions) {
      currentRegions = regions;
      pending?.abort();
      cached = undefined;
      source.clear(true);
    }
    const enabled = enabledGroups();
    const groupKey = enabled.join(",");
    if (groupKey !== currentGroupKey) {
      currentGroupKey = groupKey;
      groups = new Set(enabled);
      layer.changed();
    }
    const resolution = view.getResolution();
    const size = map.getSize();
    const extent =
      groupKey &&
      regions !== "none" &&
      size &&
      resolution !== undefined &&
      resolution < MAP_BUILDING_MAX_RESOLUTION
        ? view.calculateExtent(size)
        : undefined;
    const visible = extent && claimDetailBounds(extent);
    layer.setVisible(!!groupKey && !!visible);
    if (!groupKey || !visible || !extent) {
      pending?.abort();
      setStatus(groupKey && regions !== "none" ? "zoom" : "idle");
      return;
    }
    const margin = Math.min(getWidth(extent), getHeight(extent)) * 0.25;
    const bounds =
      claimDetailBounds(buffer(extent, margin), true) ?? claimDetailBounds(extent, true) ?? visible;
    if (
      cached &&
      cached.query.groups === groupKey &&
      cached.expires > Date.now() &&
      containsClaimBounds(cached.query, panRefreshBounds(visible, bounds))
    ) {
      setStatus(cached.truncated ? "truncated" : "ready");
      return;
    }
    if (pending) return;
    if (Date.now() < nextRequestAt) {
      schedule();
      return;
    }
    const query = {
      ...bounds,
      groups: groupKey,
      regions,
    };
    const request = new AbortController();
    pending = request;
    nextRequestAt = Date.now() + 150;
    setStatus("loading");
    void fetchBuildings(query, request.signal)
      .then(({ markers, truncated }) => {
        if (signal.aborted || request.signal.aborted || enabledGroups().join(",") !== groupKey)
          return;
        source.clear(true);
        source.addFeatures(buildingFeatures(markers));
        cached = { query, expires: Date.now() + 15_000, truncated };
        setStatus(truncated ? "truncated" : "ready");
      })
      .catch(() => {
        if (signal.aborted || request.signal.aborted) return;
        nextRequestAt = Date.now() + 1_000;
        if (enabledGroups().join(",") === groupKey) setStatus("error");
      })
      .finally(() => {
        pending = undefined;
        if (
          request.signal.aborted ||
          enabledGroups().join(",") !== groupKey ||
          (cached?.query === query && !signal.aborted)
        )
          schedule();
      });
  }

  view.on("change:center", schedule);
  view.on("change:resolution", schedule);
  map.on("change:size", schedule);
  signal.addEventListener(
    "abort",
    () => {
      clearTimeout(timer);
      pending?.abort();
      view.un("change:center", schedule);
      view.un("change:resolution", schedule);
      map.un("change:size", schedule);
    },
    { once: true },
  );
  return refresh;
}
