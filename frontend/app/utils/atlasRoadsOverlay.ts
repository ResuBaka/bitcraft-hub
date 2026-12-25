import type OlMap from "ol/Map.js";
import VectorLayer from "ol/layer/Vector.js";
import VectorSource from "ol/source/Vector.js";
import type { AtlasFetch } from "./atlasBrowserCache";
import { createPavingMotionCache, roadTileFeatures } from "./atlasRoadOverview";
import {
  atlasRoadBounds,
  createRoadTileLookup,
  ROAD_MAX_RESOLUTION,
  roadTileQuery,
  roadTileSize,
  roadTilesForView,
  type AtlasRoadsResponse,
  type RoadTile,
} from "./atlasRoads";
import { SMALL_HEX_ROW_HEIGHT, SMALL_HEX_WIDTH } from "./worldMap";
import { EMPTY_PAVING_PALETTE, type PavingPalette } from "./pavingPalette";

export type AtlasRoadsStatus =
  | "off"
  | "zoom"
  | "loading"
  | "ready"
  | "overview"
  | "truncated"
  | "error";
const REFRESH_MS = 15_000;
const MAX_REQUESTS = 3;
const CACHE_SIZE = 32;

type Entry = {
  data: AtlasRoadsResponse;
  features: ReturnType<typeof roadTileFeatures>;
  lookup?: ReturnType<typeof createRoadTileLookup>;
  until: number;
  status: "ready" | "overview" | "truncated";
};

// The API emits runs in row order. Revalidation and browser-cache previews
// often yield identical paving; retain the compiled paths and GPU textures.
function samePaving(a: AtlasRoadsResponse, b: AtlasRoadsResponse) {
  if (a.scale !== b.scale || a.truncated !== b.truncated || a.runs.length !== b.runs.length)
    return false;
  return a.runs.every(([first, last, row, type], i) => {
    const run = b.runs[i]!;
    return (
      run[0] === first &&
      run[1] === last &&
      run[2] === row &&
      run[3] === type &&
      (type === undefined || a.tiers?.[type] === b.tiers?.[type])
    );
  });
}

export function createAtlasRoadsOverlay(
  map: OlMap,
  layerIndex: number,
  signal: AbortSignal,
  enabled: () => boolean,
  setStatus: (status: AtlasRoadsStatus) => void,
  fetchRoads: AtlasFetch<ReturnType<typeof roadTileQuery>, AtlasRoadsResponse>,
  regionScope: () => string | undefined = () => undefined,
  saturation: () => number = () => 1,
  palette: () => PavingPalette = () => EMPTY_PAVING_PALETTE,
) {
  const source = new VectorSource({ wrapX: false });
  const layer = new VectorLayer({
    className: "ol-layer atlas-paving-layer",
    source,
    visible: false,
    maxResolution: ROAD_MAX_RESOLUTION,
    renderBuffer: 32,
    updateWhileAnimating: true,
    updateWhileInteracting: true,
  });
  map.getLayers().insertAt(layerIndex, layer);
  const view = map.getView();
  const motionCache = createPavingMotionCache();
  layer.on("prerender", () => motionCache.beginFrame(view.getInteracting(), view.getAnimating()));
  const cache = new Map<string, Entry>();
  const mounted = new Map<string, Entry>();
  const pending = new Map<string, AbortController>();
  const failed = new Map<string, number>();
  let regions: string | undefined;
  let wanted: RoadTile[] = [];
  let mountedSize = 0;
  let queued: ReturnType<typeof setTimeout> | undefined;
  let expiry: ReturnType<typeof setTimeout> | undefined;

  function schedule() {
    if (signal.aborted || !enabled() || queued !== undefined) return;
    queued = setTimeout(refresh, 16);
  }

  function display() {
    const visible = wanted.filter((tile) => tile.visible);
    const size = visible[0]!.size;
    const complete = visible.every((tile) => cache.has(tile.key));
    const error = visible.some((tile) => failed.has(tile.key));
    if (error) setStatus("error");
    else if (!complete) setStatus("loading");
    else if (visible.some((tile) => cache.get(tile.key)?.status === "truncated"))
      setStatus("truncated");
    else if (visible.some((tile) => cache.get(tile.key)?.status === "overview"))
      setStatus("overview");
    else setStatus("ready");

    // Keep the previous level intact while the replacement zoom loads. Within
    // a level, only add or replace the sections that actually changed.
    if (mounted.size && mountedSize !== size && !complete && !error) return;
    mountedSize = size;
    const keys = new Set(wanted.map((tile) => tile.key));
    for (const [key, entry] of mounted) {
      if (keys.has(key) && entry === cache.get(key)) continue;
      source.removeFeatures(entry.features);
      mounted.delete(key);
    }
    for (const { key } of wanted) {
      const entry = cache.get(key);
      if (!entry || mounted.has(key)) continue;
      mounted.set(key, entry);
      source.addFeatures(entry.features);
    }
  }

  function request(tile: RoadTile) {
    const { key } = tile;
    const controller = new AbortController();
    pending.set(key, controller);
    const publish = (data: AtlasRoadsResponse, fresh: boolean) => {
      if (controller.signal.aborted) return;
      const previous = cache.get(key);
      if (previous && !fresh) return;
      if (previous && samePaving(previous.data, data)) {
        previous.until = Date.now() + REFRESH_MS;
        display();
        return;
      }
      const scale = data.scale ?? 1;
      cache.set(key, {
        data,
        features: roadTileFeatures(data, tile, saturation, palette, motionCache),
        lookup: scale === 1 ? createRoadTileLookup(data) : undefined,
        until: fresh ? Date.now() + REFRESH_MS : 0,
        status: data.truncated ? "truncated" : scale > 1 ? "overview" : "ready",
      });
      display();
    };
    void fetchRoads(
      roadTileQuery(tile, regions),
      controller.signal,
      cache.has(key) ? undefined : (cached) => publish(cached, false),
    )
      .then((data) => publish(data, true))
      .catch(() => {
        if (!controller.signal.aborted) {
          failed.set(key, Date.now() + REFRESH_MS);
          display();
        }
      })
      .finally(() => {
        if (controller.signal.aborted) return;
        pending.delete(key);
        pump();
      });
  }

  function pump() {
    clearTimeout(expiry);
    const now = Date.now();
    let next = Infinity;
    for (const tile of wanted) {
      if (pending.has(tile.key)) continue;
      // Warm neighboring tiles once. Refresh them only when they become visible.
      if (!tile.visible && (cache.has(tile.key) || failed.has(tile.key))) continue;
      const until = failed.get(tile.key) ?? cache.get(tile.key)?.until ?? 0;
      if (until > now) {
        next = Math.min(next, until);
        continue;
      }
      // Keep a slot for a new visible tile during rapid pans.
      if (pending.size >= (tile.visible ? MAX_REQUESTS : MAX_REQUESTS - 1)) break;
      failed.delete(tile.key);
      request(tile);
    }
    if (next < Infinity) expiry = setTimeout(refresh, next - now);
  }

  function cancelRequests() {
    clearTimeout(expiry);
    for (const controller of pending.values()) controller.abort();
    pending.clear();
    failed.clear();
  }

  function refresh(retry = false) {
    if (retry) failed.clear();
    clearTimeout(queued);
    queued = undefined;
    if (signal.aborted) return;
    const scope = regionScope();
    if (scope !== regions) {
      regions = scope;
      cancelRequests();
      mounted.clear();
      cache.clear();
      motionCache.clear();
      source.clear(true);
    }
    const resolution = view.getResolution();
    const size = map.getSize();
    const active = enabled();
    const visible =
      active &&
      regions !== "none" &&
      size &&
      resolution !== undefined &&
      resolution < ROAD_MAX_RESOLUTION
        ? atlasRoadBounds(view.calculateExtent(size))
        : undefined;
    layer.setVisible(!!visible);
    if (!visible || resolution === undefined) {
      cancelRequests();
      motionCache.clear();
      wanted = [];
      setStatus(!active ? "off" : regions === "none" ? "ready" : "zoom");
      return;
    }
    let tileSize = roadTileSize(visible, resolution);
    // Exact paths are resolution-independent. Zoom through an already
    // detailed settlement without downloading the same paving in smaller pieces.
    if (mountedSize > tileSize) {
      const now = Date.now();
      const covered = roadTilesForView(visible, mountedSize).every(({ key }) => {
        const entry = cache.get(key);
        return entry?.status === "ready" && entry.until > now;
      });
      if (covered) tileSize = mountedSize;
    }
    wanted = roadTilesForView(visible, tileSize);
    // Avoid loading the surrounding ring at each intermediate zoom level.
    const target = view.getState().nextResolution;
    if (view.getAnimating() && Number.isFinite(target) && target !== resolution)
      wanted = wanted.filter((tile) => tile.visible);
    const keys = new Set(wanted.map((tile) => tile.key));
    for (const [key, controller] of pending) {
      if (keys.has(key)) continue;
      controller.abort();
      pending.delete(key);
    }
    for (const key of failed.keys()) if (!keys.has(key)) failed.delete(key);
    // Touch active tiles before evicting old ones. Reversing a drag can reuse
    // their features and textures immediately, without a cache-storage read.
    let reserved = 0;
    for (const key of keys) {
      const entry = cache.get(key);
      if (!entry) {
        reserved++;
        continue;
      }
      cache.delete(key);
      cache.set(key, entry);
    }
    for (const key of cache.keys()) {
      if (cache.size + reserved <= CACHE_SIZE || keys.has(key)) break;
      cache.delete(key);
    }
    display();
    pump();
  }

  function tileAt(x: number, z: number) {
    if (!layer.getVisible() || !mountedSize) return;
    const west = Math.floor((x / SMALL_HEX_WIDTH + 0.25) / mountedSize) * mountedSize;
    const south = Math.floor((z / SMALL_HEX_ROW_HEIGHT + 0.5) / mountedSize) * mountedSize;
    return mounted.get(`${mountedSize}/${west}/${south}`)?.lookup?.(x, z);
  }

  view.on("change:center", schedule);
  view.on("change:resolution", schedule);
  map.on("change:size", schedule);
  signal.addEventListener(
    "abort",
    () => {
      clearTimeout(queued);
      cancelRequests();
      view.un("change:center", schedule);
      view.un("change:resolution", schedule);
      map.un("change:size", schedule);
    },
    { once: true },
  );
  return { refresh, tileAt };
}
