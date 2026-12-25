import Feature from "ol/Feature.js";
import type OlMap from "ol/Map.js";
import { buffer, getCenter, getHeight, getWidth } from "ol/extent.js";
import MultiPoint from "ol/geom/MultiPoint.js";
import Point from "ol/geom/Point.js";
import VectorLayer from "ol/layer/Vector.js";
import type { Pixel } from "ol/pixel.js";
import VectorSource from "ol/source/Vector.js";
import { Circle as CircleStyle, Fill, Icon, Stroke, Style, Text } from "ol/style.js";
import type { AtlasFetch } from "./atlasBrowserCache";
import { resourceDensity } from "./atlasResourceDensity";
import type { AtlasResourceChange } from "./atlasResourceUpdates";
import { ATLAS_LAYER_ORDER, ATLAS_LABEL_GROUP, type AtlasMarkerScale } from "./atlasMarkerScale";
import {
  atlasResourceColor,
  atlasResourceRegions,
  atlasResourceTextColor,
  groupResourceNodes,
  placeResourceClusters,
  resourceClusterBounds,
  resourceClusterLevel,
  resourceClusterRadius,
  resourceClusterWorldBounds,
  resourceSpriteSize,
  RESOURCE_MAX_RESOLUTION,
  type AtlasResourceClustersResponse,
  type AtlasResourceColors,
  type AtlasResourcesResponse,
} from "./atlasResources";
import {
  claimBuildingBounds,
  claimDetailBounds,
  containsClaimBounds,
  panRefreshBounds,
  type ClaimDetailBounds,
} from "./claimMapDetails";
import { SMALL_HEX_ROW_HEIGHT, SMALL_HEX_WIDTH, type WorldMapRegion } from "./worldMap";

export type ResourcesStatus =
  | "off"
  | "select"
  | "loading"
  | "sync"
  | "ready"
  | "clusters"
  | "partial"
  | "empty"
  | "truncated"
  | "error";
type Query = ClaimDetailBounds & { ids: string; regions: string };
type DetailQuery = Query & { centerX: number; centerZ: number };
type ClusterQuery = Query & { level: number };
type Plan =
  | { mode: "detail"; query: DetailQuery; visible: ClaimDetailBounds }
  | { mode: "clusters"; query: ClusterQuery; visible: ClaimDetailBounds };
type Cached = { plan: Plan; expires: number; status: ResourcesStatus };
type Cluster = ReturnType<typeof placeResourceClusters>[number];
const compact = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 });
const VIEW_REFRESH_MS = 32;
const REQUEST_INTERVAL_MS = 160;
const SETTLED_LEAD_MS = 80;
const LIMITED_INTERVAL_MS = 250;

function paintCluster(style: Style, color: string) {
  const marker = style.getImage() as CircleStyle;
  const dark = atlasResourceTextColor(color) === "#ffffff";
  marker.setFill(new Fill({ color }));
  marker.setStroke(new Stroke({ color: dark ? "#e4ebec" : "#102432", width: 1.4 }));
  style.getText()?.setFill(new Fill({ color: dark ? "#ffffff" : color }));
}

function shadedResourceIcon(image: HTMLImageElement, scale: number) {
  // Lift dark sprites off the terrain without a hard outline or backplate.
  // Paint at 2× resolution to keep the shadow consistent at every zoom.
  const density = 2;
  const width = image.naturalWidth * scale * density;
  const height = image.naturalHeight * scale * density;
  const canvas = document.createElement("canvas");
  canvas.width = Math.ceil(width) + 4 * density;
  canvas.height = Math.ceil(height) + 4 * density;
  const ctx = canvas.getContext("2d");
  if (!ctx) return new Icon({ img: image, scale });

  ctx.shadowColor = "rgba(12, 19, 25, 0.65)";
  ctx.shadowBlur = 1.5 * density;
  ctx.shadowOffsetY = 0.65 * density;
  if (typeof ctx.filter === "string") ctx.filter = "brightness(1.3)";
  ctx.drawImage(image, (canvas.width - width) / 2, (canvas.height - height) / 2, width, height);
  return new Icon({ img: canvas, scale: 1 / density });
}

function intersects(a: ClaimDetailBounds, b: ClaimDetailBounds) {
  return a.minX <= b.maxX && a.maxX >= b.minX && a.minZ <= b.maxZ && a.maxZ >= b.minZ;
}

// A cache preview, a socket reset and a live refresh can all return the
// same rows. Compare the numeric tuples before rebuilding pixels or geometry.
function sameRows(a: (number | undefined)[][], b: (number | undefined)[][]) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    const left = a[i]!;
    const right = b[i]!;
    if (left.length !== right.length) return false;
    for (let j = 0; j < left.length; j++) if (left[j] !== right[j]) return false;
  }
  return true;
}

export function createAtlasResourcesOverlay(
  map: OlMap,
  layerIndex: number,
  regions: WorldMapRegion[],
  signal: AbortSignal,
  settings: () => {
    enabled: boolean;
    ids: readonly number[];
    disabledRegions?: ReadonlySet<number>;
  },
  setStatus: (status: ResourcesStatus) => void,
  fetchResources: AtlasFetch<DetailQuery, AtlasResourcesResponse>,
  fetchClusters: AtlasFetch<ClusterQuery, AtlasResourceClustersResponse>,
  markerScale?: AtlasMarkerScale,
) {
  const clusterSource = new VectorSource<Feature<Point>>({ wrapX: false });
  type NodeStyles = {
    url?: string;
    dots: Map<number, Style>;
    icon?: { image: HTMLImageElement; size: number; styles: Map<number, Style> };
  };
  const styles = new Map<number, NodeStyles>();
  let icons: ReadonlyMap<number, string> = new Map();
  let colors: AtlasResourceColors = {};
  const dotStyle = (color: string, radius: number) =>
    new Style({
      image: new CircleStyle({
        radius,
        fill: new Fill({ color }),
        stroke: new Stroke({ color: "#102432", width: 1 }),
      }),
    });
  let selected = new Set<number>();
  const layer = new VectorLayer({
    className: "ol-layer atlas-resource-nodes",
    source: new VectorSource<Feature<MultiPoint>>({ wrapX: false }),
    visible: false,
    maxResolution: RESOURCE_MAX_RESOLUTION,
    updateWhileAnimating: true,
    updateWhileInteracting: true,
    style: (feature, resolution) => {
      const id = feature.get("resourceId") as number;
      if (!selected.has(id)) return;
      const url = icons.get(id);
      let entry = styles.get(id);
      if (!entry || entry.url !== url) {
        const next: NodeStyles = {
          url,
          dots: new Map(),
        };
        styles.set(id, next);
        entry = next;
        if (url) {
          const image = new Image();
          image.onload = () => {
            const size = Math.max(image.naturalWidth, image.naturalHeight);
            if (!size || signal.aborted || styles.get(id) !== next || icons.get(id) !== url) return;
            next.icon = { image, size, styles: new Map() };
            layer.changed();
          };
          // Keep the colored dot while loading, or if the sprite is unavailable.
          image.src = url;
        }
      }
      // At the cluster handoff a small hex can be less than two pixels wide.
      // Keep every node, but wait until the sprites can be distinguished.
      if (!entry.icon || resolution >= 2.5) {
        const radius = Math.max(2.5, Math.min(4, Math.round(7 / Math.sqrt(resolution)) / 2));
        let dot = entry.dots.get(radius);
        if (!dot) {
          dot = dotStyle(atlasResourceColor(id, colors), radius);
          entry.dots.set(radius, dot);
        }
        return markerScale?.apply(dot) ?? dot;
      }
      const { image, size, styles: iconStyles } = entry.icon;
      const pixels = resourceSpriteSize(resolution, feature.get("spacing"));
      let style = iconStyles.get(pixels);
      if (!style) {
        style = new Style({
          image: shadedResourceIcon(image, pixels / size),
        });
        iconStyles.set(pixels, style);
      }
      return markerScale?.apply(style) ?? style;
    },
  });
  const clusterLayer = new VectorLayer({
    className: "ol-layer atlas-resource-clusters",
    source: clusterSource,
    visible: false,
    updateWhileAnimating: true,
    updateWhileInteracting: true,
    declutter: ATLAS_LABEL_GROUP,
    zIndex: ATLAS_LAYER_ORDER.clusters,
    renderOrder: (a, b) => Number(b.get("count")) - Number(a.get("count")),
  });
  clusterLayer.on("prerender", (event) => clusterCache?.drawDensity(event, colors));
  markerScale?.track(layer);
  markerScale?.track(clusterLayer, () => {
    clusterSource.forEachFeature((feature) => {
      markerScale.apply(feature.getStyle() as Style);
    });
  });
  map.getLayers().insertAt(layerIndex, layer);
  map.getLayers().insertAt(layerIndex + 1, clusterLayer);
  const view = map.getView();
  let currentIds = "";
  let currentDisabledRegions: ReadonlySet<number> | undefined;
  let enabledRegions = regions;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let scheduledAt = 0;
  let syncTimer: ReturnType<typeof setTimeout> | undefined;
  let pending: { controller: AbortController; plan: Plan; invalidated: boolean } | undefined;
  let liveTimer: ReturnType<typeof setTimeout> | undefined;
  let nextLiveRefreshAt = 0;
  let nextMotionAt = 0;
  let backoffUntil = 0;
  let waitingForReset = false;
  let detailCache: (Cached & { nodes: AtlasResourcesResponse["nodes"] }) | undefined;
  let clusterCache:
    | (Cached & {
        samples: AtlasResourceClustersResponse["clusters"];
        level: number;
        drawDensity: ReturnType<typeof resourceDensity>;
        radius?: number;
      })
    | undefined;

  function layoutClusters() {
    const resolution = view.getResolution();
    if (!clusterCache || resolution === undefined) return;
    const { level, samples } = clusterCache;
    const radius = resourceClusterRadius(level, resolution);
    if (clusterCache.radius === radius) return;
    clusterCache.radius = radius;
    clusterSource.clear(true);
    clusterSource.addFeatures(
      placeResourceClusters(samples, level, radius).map((cluster) => {
        const { center, count, id } = cluster;
        const color = atlasResourceColor(id, colors);
        const feature = new Feature({
          geometry: new Point(center),
          cluster,
          count,
          resourceId: id,
        });
        const style = new Style({
          image: new CircleStyle({ radius: 3 + Math.min(2, Math.log10(count)) }),
          text:
            count === 1
              ? undefined
              : new Text({
                  text: compact.format(count),
                  textAlign: "left",
                  offsetX: 9,
                  padding: [5, 6, 5, 2],
                  font: "700 12px system-ui, sans-serif",
                  stroke: new Stroke({ color: "#0c202a", width: 3.5 }),
                }),
        });
        paintCluster(style, color);
        feature.setStyle(markerScale?.apply(style) ?? style);
        return feature;
      }),
    );
  }

  function retryWhenSynced() {
    if (syncTimer !== undefined) return;
    syncTimer = setTimeout(() => {
      syncTimer = undefined;
      refresh();
    }, 16_000);
  }

  function requestAt() {
    const moving = view.getInteracting() || view.getAnimating();
    return Math.max(backoffUntil, nextMotionAt - (moving ? 0 : SETTLED_LEAD_MS));
  }

  function scheduleAt(at: number) {
    // A moveend can bring an already queued drag refresh forward.
    if (timer !== undefined && scheduledAt <= at) return;
    clearTimeout(timer);
    scheduledAt = at;
    timer = setTimeout(
      () => {
        timer = undefined;
        waitingForReset = false;
        refresh();
      },
      Math.max(0, at - Date.now()),
    );
  }

  function schedule() {
    if (!currentIds || signal.aborted || timer !== undefined) return;
    scheduleAt(Math.max(Date.now() + VIEW_REFRESH_MS, requestAt()));
  }

  function requestPlan(extent: number[], resolution: number, ids: string): Plan | undefined {
    const margin = Math.min(getWidth(extent), getHeight(extent)) * 0.2;
    const buffered = buffer(extent, margin);
    const detail = resolution < RESOURCE_MAX_RESOLUTION ? claimDetailBounds(extent) : undefined;
    if (detail) {
      // Once a view is capped, don't spend the next request's budget on
      // offscreen nodes or round its area up to whole chunks.
      const limited = detailCache?.status === "truncated" && detailCache.plan.query.ids === ids;
      const bounds = limited ? detail : (claimDetailBounds(buffered, true) ?? detail);
      const [x, z] = getCenter(extent);
      const centerX = Math.max(
        detail.minX,
        Math.min(detail.maxX, Math.round(x! / SMALL_HEX_WIDTH)),
      );
      const centerZ = Math.max(
        detail.minZ,
        Math.min(detail.maxZ, Math.round(z! / SMALL_HEX_ROW_HEIGHT)),
      );
      const names = atlasResourceRegions(bounds, enabledRegions);
      if (names.length && names.length <= 4)
        return {
          mode: "detail",
          query: { ...bounds, centerX, centerZ, ids, regions: names.join(",") },
          visible: detail,
        };
      const visibleRegions = atlasResourceRegions(detail, enabledRegions);
      if (visibleRegions.length && visibleRegions.length <= 4)
        return {
          mode: "detail",
          query: { ...detail, centerX, centerZ, ids, regions: visibleRegions.join(",") },
          visible: detail,
        };
    }
    const world = claimBuildingBounds(extent);
    if (!world) return;
    // Include a full marker neighborhood offscreen, even on narrow displays.
    // Choose the sampling level with that margin so it fits the API limit.
    const padded = margin >= 100 * resolution ? buffered : buffer(extent, 100 * resolution);
    const coverage = claimBuildingBounds(padded) ?? world;
    const level = resourceClusterLevel(coverage, resolution);
    const visible = resourceClusterBounds(world, level);
    const bounds = resourceClusterBounds(coverage, level);
    const names = atlasResourceRegions(resourceClusterWorldBounds(bounds, level), enabledRegions);
    if (names.length) {
      return {
        mode: "clusters",
        query: { ...bounds, ids, regions: names.join(","), level },
        visible,
      };
    }
  }

  function currentPlan(ids: string) {
    const resolution = view.getResolution();
    const size = map.getSize();
    if (ids && size && resolution !== undefined)
      return requestPlan(view.calculateExtent(size), resolution, ids);
  }

  function compatible(a: Plan, b: Plan) {
    return (
      a.query.ids === b.query.ids &&
      a.mode === b.mode &&
      (a.mode !== "clusters" || (b.mode === "clusters" && a.query.level === b.query.level))
    );
  }

  function covers(cache: Cached | undefined, plan: Plan) {
    return (
      !!cache &&
      cache.expires > Date.now() &&
      compatible(cache.plan, plan) &&
      // After a capped result, the successful close-up may deliberately
      // contain only the visible area. Don't immediately ask for padding.
      (containsClaimBounds(cache.plan.visible, plan.visible) ||
        containsClaimBounds(cache.plan.query, panRefreshBounds(plan.visible, plan.query))) &&
      // A capped frame is only valid for its original viewport. A closer
      // zoom must fetch again even if it fits inside the previous bounds.
      (cache.status !== "truncated" ||
        (cache.plan.mode === "detail" &&
          plan.mode === "detail" &&
          cache.plan.query.centerX === plan.query.centerX &&
          cache.plan.query.centerZ === plan.query.centerZ &&
          containsClaimBounds(cache.plan.visible, plan.visible) &&
          containsClaimBounds(plan.visible, cache.plan.visible)))
    );
  }

  function refresh(subscribing = false) {
    if (signal.aborted) return;
    const { enabled, ids, disabledRegions } = settings();
    const regionsChanged = disabledRegions !== currentDisabledRegions;
    if (regionsChanged) {
      currentDisabledRegions = disabledRegions;
      enabledRegions = regions.filter(({ id }) => !disabledRegions?.has(id));
    }
    const idKey = enabled ? ids.join(",") : "";
    const selectionChanged = idKey !== currentIds;
    if (selectionChanged) {
      currentIds = idKey;
      selected = new Set(enabled ? ids : []);
    }
    if (regionsChanged || selectionChanged) clearFrames();
    const plan = currentPlan(idKey);
    if (!plan) {
      // While panning outside a covered region the same frame can stay
      // mounted; its features will naturally pan out of view.
      clearTimeout(syncTimer);
      syncTimer = undefined;
      setStatus(!enabled ? "off" : !idKey ? "select" : "empty");
      return;
    }
    const cache = plan.mode === "detail" ? detailCache : clusterCache;
    const available = covers(cache, plan);
    const hasClusters = clusterCache?.plan.query.ids === idKey;
    const details = detailCache?.plan.query.ids === idKey ? detailCache.plan : undefined;
    // Expiring or leaving the cached bounds triggers a fetch, not a switch
    // back to cluster badges after individual nodes are already on screen.
    const showDetails =
      plan.mode === "detail" &&
      !!details &&
      (layer.getVisible() || intersects(details.query, plan.visible));
    layer.setVisible(showDetails);
    clusterLayer.setVisible(!showDetails && hasClusters);
    if (plan.mode === "clusters" && clusterCache?.level === plan.query.level) layoutClusters();
    if (
      pending &&
      (!compatible(pending.plan, plan) || !intersects(pending.plan.query, plan.visible))
    ) {
      pending.controller.abort();
    }
    if (available && cache) {
      setStatus(cache.status);
      if (cache.status === "partial") retryWhenSynced();
      return;
    }
    // Give the first socket reset up to one normal refresh interval (32 ms)
    // to start the query. A later reset still invalidates any in-flight data.
    if (
      subscribing &&
      !detailCache &&
      !clusterCache &&
      (!pending || pending.controller.signal.aborted)
    )
      waitingForReset = true;
    if (waitingForReset) {
      setStatus("loading");
      scheduleAt(Date.now() + VIEW_REFRESH_MS);
      return;
    }
    if (pending) return;
    const at = requestAt();
    const started = Date.now();
    if (at > started) {
      scheduleAt(at);
      return;
    }
    clearTimeout(timer);
    timer = undefined;
    const controller = new AbortController();
    const request = { controller, plan, invalidated: false };
    pending = request;
    // Let a settled camera or filter change start early once. Charge that
    // time to the next interval, including across rapid selection changes.
    nextMotionAt = Math.max(started, nextMotionAt) + REQUEST_INTERVAL_MS;
    if (!hasClusters && !details) setStatus("loading");
    let completed = false;
    let limited = false;
    const canPublish = () => {
      if (controller.signal.aborted || signal.aborted) return false;
      const current = currentPlan(currentIds);
      if (!current || !compatible(plan, current) || !intersects(plan.query, current.visible))
        return false;
      // A response started before reversing direction shouldn't replace
      // a frame that still covers more of the current view.
      return (
        !cache ||
        !compatible(cache.plan, current) ||
        !containsClaimBounds(cache.plan.query, current.visible) ||
        containsClaimBounds(plan.query, current.visible)
      );
    };
    const shouldPreview =
      !cache ||
      !compatible(cache.plan, plan) ||
      !containsClaimBounds(cache.plan.query, plan.visible);
    void (async () => {
      if (plan.mode === "detail") {
        const publish = (data: AtlasResourcesResponse, fresh: boolean) => {
          if (!canPublish()) return;
          if (!detailCache || !sameRows(detailCache.nodes, data.nodes)) {
            const nodes = data.nodes.filter(([, , id]) => selected.has(id));
            layer.setSource(
              new VectorSource({
                wrapX: false,
                features: Array.from(
                  groupResourceNodes(nodes),
                  ({ resourceId, spacing, points }) =>
                    new Feature({ geometry: new MultiPoint(points), resourceId, spacing }),
                ),
              }),
            );
          }
          detailCache = {
            plan,
            nodes: data.nodes,
            expires: fresh && !request.invalidated ? Date.now() + 15_000 : 0,
            status: data.truncated ? "truncated" : data.nodes.length ? "ready" : "empty",
          };
          if (!fresh) {
            setStatus(detailCache.status);
            refresh();
          }
        };
        const data = await fetchResources(
          plan.query,
          controller.signal,
          shouldPreview ? (cached) => publish(cached, false) : undefined,
        );
        completed = !controller.signal.aborted && !signal.aborted;
        limited = data.truncated;
        publish(data, true);
      } else {
        const publish = (data: AtlasResourceClustersResponse, fresh: boolean) => {
          if (!canPublish()) return;
          const { level } = plan.query;
          const previous = clusterCache;
          const unchanged =
            previous &&
            previous.level === level &&
            containsClaimBounds(previous.plan.query, plan.query) &&
            containsClaimBounds(plan.query, previous.plan.query) &&
            sameRows(previous.samples, data.clusters);
          clusterCache = {
            drawDensity: unchanged
              ? previous.drawDensity
              : resourceDensity(data.clusters, plan.query),
            radius: unchanged ? previous.radius : undefined,
            plan,
            level,
            samples: data.clusters,
            expires: fresh && !request.invalidated ? Date.now() + 15_000 : 0,
            status: data.partial ? "partial" : data.clusters.length ? "clusters" : "empty",
          };
          layoutClusters();
          if (!fresh) {
            setStatus(clusterCache.status);
            refresh();
          }
        };
        const data = await fetchClusters(
          plan.query,
          controller.signal,
          shouldPreview ? (cached) => publish(cached, false) : undefined,
        );
        completed = !controller.signal.aborted && !signal.aborted;
        limited = data.partial;
        publish(data, true);
      }
    })()
      .catch((error: unknown) => {
        if (controller.signal.aborted || signal.aborted) return;
        backoffUntil = Date.now() + 1_000;
        const waitingForSync =
          error instanceof Error && "statusCode" in error && error.statusCode === 503;
        setStatus(waitingForSync ? "sync" : "error");
        if (waitingForSync) retryWhenSynced();
      })
      .finally(() => {
        pending = undefined;
        // Include decoding and layout in the cost. Keep the old interval for
        // capped views even when the API answered quickly.
        const elapsed = Date.now() - started;
        const interval = limited ? LIMITED_INTERVAL_MS : Math.min(LIMITED_INTERVAL_MS, 2 * elapsed);
        backoffUntil = Math.max(backoffUntil, started + interval);
        if (controller.signal.aborted || (completed && !request.invalidated)) refresh();
        else if (request.invalidated) scheduleLiveRefresh();
      });
  }

  function clearFrames() {
    clearTimeout(timer);
    timer = undefined;
    waitingForReset = false;
    clearTimeout(liveTimer);
    liveTimer = undefined;
    clearTimeout(syncTimer);
    syncTimer = undefined;
    pending?.controller.abort();
    detailCache = clusterCache = undefined;
    layer.getSource()?.clear(true);
    clusterSource.clear(true);
    layer.setVisible(false);
    clusterLayer.setVisible(false);
  }

  function scheduleLiveRefresh() {
    if (liveTimer !== undefined || signal.aborted) return;
    liveTimer = setTimeout(
      () => {
        liveTimer = undefined;
        if (pending) return;
        nextLiveRefreshAt = Date.now() + 1_000;
        refresh();
      },
      Math.max(150, nextLiveRefreshAt - Date.now()),
    );
  }

  function invalidate(changes?: AtlasResourceChange[]) {
    if (signal.aborted || !settings().enabled) return;
    if (!changes && waitingForReset) {
      waitingForReset = false;
      clearTimeout(timer);
      timer = undefined;
      refresh();
      return;
    }
    const affected = (plan: Plan) => {
      if (!changes) return true;
      const { query } = plan;
      const bounds =
        plan.mode === "clusters" ? resourceClusterWorldBounds(plan.query, plan.query.level) : query;
      const ids = query.ids.split(",");
      const regions = query.regions.split(",");
      return changes.some(
        (change) =>
          !!change &&
          regions.includes(String(change.region)) &&
          (change.areas === null ||
            ids.some((id) => {
              const area = change.areas?.[id];
              return (
                Array.isArray(area) &&
                intersects(bounds, {
                  minX: area[0],
                  minZ: area[1],
                  maxX: area[2],
                  maxZ: area[3],
                })
              );
            })),
      );
    };
    if (detailCache && affected(detailCache.plan)) detailCache.expires = 0;
    if (clusterCache && affected(clusterCache.plan)) clusterCache.expires = 0;
    if (pending && affected(pending.plan)) pending.invalidated = true;
    const current = currentPlan(currentIds);
    if (current && affected(current)) scheduleLiveRefresh();
  }

  function clusterAtPixel(pixel: Pixel): Cluster | undefined {
    if (!clusterLayer.getVisible()) return;
    return map.forEachFeatureAtPixel(pixel, (feature) => feature.get("cluster") as Cluster, {
      layerFilter: (candidate) => candidate === clusterLayer,
      hitTolerance: 2,
    });
  }

  function zoomToCluster({ center, extent }: Cluster) {
    const resolution = view.getResolution();
    const size = map.getSize();
    if (!size || !resolution) return;
    // Focus the marker, allowing room on both sides for an asymmetric patch.
    // On small screens still move in by at least one zoom level.
    const [x, z] = center;
    const fit = Math.max(
      (2 * Math.max(x - extent[0], extent[2] - x)) / Math.max(1, size[0]! - 72),
      (2 * Math.max(z - extent[1], extent[3] - z)) / Math.max(1, size[1]! - 72),
    );
    view.cancelAnimations();
    view.animate({
      center,
      resolution: Math.max(resolution / 4, Math.min(resolution / 2, fit)),
      duration: 320,
    });
  }

  function setIcons(next: ReadonlyMap<number, string>) {
    icons = next;
    layer.changed();
  }

  function setColors(next: AtlasResourceColors) {
    const previous = colors;
    colors = next;
    for (const [id, entry] of styles) {
      if (next[id] !== previous[id]) entry.dots.clear();
    }
    clusterSource.forEachFeature((feature) => {
      const id = feature.get("resourceId") as number;
      if (next[id] === previous[id]) return;
      paintCluster(feature.getStyle() as Style, atlasResourceColor(id, colors));
    });
    layer.changed();
    clusterLayer.changed();
  }

  view.on("change:center", schedule);
  view.on("change:resolution", schedule);
  map.on("change:size", schedule);
  signal.addEventListener(
    "abort",
    () => {
      clearTimeout(timer);
      clearTimeout(liveTimer);
      clearTimeout(syncTimer);
      pending?.controller.abort();
      view.un("change:center", schedule);
      view.un("change:resolution", schedule);
      map.un("change:size", schedule);
    },
    { once: true },
  );
  return { refresh, invalidate, clusterAtPixel, zoomToCluster, setIcons, setColors };
}
