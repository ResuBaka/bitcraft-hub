import { useDebounceFn } from "@vueuse/core";
import {
  ATLAS_WALK_SPEED,
  measureAtlasDistance,
  type AtlasRoute,
  type MeasurementPoint,
} from "~/utils/atlasMeasurement";
import { atlasResourceRegions, type AtlasResourcesResponse } from "~/utils/atlasResources";
import type { AtlasResourceChange } from "~/utils/atlasResourceUpdates";
import { claimDetailBounds } from "~/utils/claimMapDetails";
import {
  LARGE_HEX_WIDTH,
  SMALL_HEX_ROW_HEIGHT,
  SMALL_HEX_WIDTH,
  smallHexCenter,
  type WorldMapAtlas,
} from "~/utils/worldMap";

export const NEARBY_RESOURCE_RADIUS = 100;
const radius = NEARBY_RESOURCE_RADIUS * LARGE_HEX_WIDTH;
const limit = 5;

export type NearbyResource = {
  key: string;
  id: number;
  point: MeasurementPoint;
  distance: number;
  seconds: number;
  path?: MeasurementPoint[];
};

export function useAtlasNearbyResources(
  base: string | undefined,
  terrain: Ref<WorldMapAtlas | undefined>,
  selectedIds: Ref<number[]>,
  disabledRegions: Ref<ReadonlySet<number>>,
) {
  const origin = shallowRef<{ point: MeasurementPoint; label: string }>();
  const lines = ref<"none" | "straight" | "terrain">("none");
  const lineTarget = ref("");
  const type = ref<number>();
  const results = shallowRef<NearbyResource[]>([]);
  const status = ref<"idle" | "loading" | "ready" | "partial" | "error">("idle");
  const routing = ref(false);
  const revision = ref(0);
  const plan = computed(() => {
    const snapshot = terrain.value;
    const start = origin.value?.point;
    const ids = selectedIds.value.filter((id) => type.value === undefined || id === type.value);
    if (!base || !snapshot || !start || !ids.length) return;
    const [x, z] = start;
    const bounds = claimDetailBounds([x - radius, z - radius, x + radius, z + radius]);
    if (!bounds) return;
    const regions = atlasResourceRegions(bounds, snapshot.regions).filter(
      (id) => !disabledRegions.value.has(id),
    );
    const centerX = Math.min(bounds.maxX, Math.max(bounds.minX, Math.round(x / SMALL_HEX_WIDTH)));
    const centerZ = Math.min(
      bounds.maxZ,
      Math.max(bounds.minZ, Math.round(z / SMALL_HEX_ROW_HEIGHT)),
    );
    return { snapshot, start, ids, regions, bounds, centerX, centerZ };
  });

  watch(
    selectedIds,
    (ids) => {
      if (type.value !== undefined && !ids.includes(type.value)) type.value = undefined;
    },
    { flush: "sync" },
  );

  watch(results, (nodes) => {
    if (lineTarget.value && !nodes.some(({ key }) => key === lineTarget.value))
      lineTarget.value = "";
  });

  const refresh = useDebounceFn(
    () => {
      revision.value++;
    },
    350,
    { maxWait: 2_000 },
  );
  function invalidate(changes?: AtlasResourceChange[]) {
    const current = plan.value;
    if (!current?.regions.length) return;
    const bounds = current.bounds;
    if (
      !changes ||
      changes.some(
        (change) =>
          change &&
          current.regions.includes(change.region) &&
          (change.areas === null ||
            current.ids.some((id) => {
              const area = change.areas?.[id];
              return (
                Array.isArray(area) &&
                area[0] <= bounds.maxX &&
                area[1] <= bounds.maxZ &&
                area[2] >= bounds.minX &&
                area[3] >= bounds.minZ
              );
            })),
      )
    )
      void refresh();
  }

  watch([plan, revision], async ([next], [previous], onCleanup) => {
    if (next !== previous) results.value = [];
    routing.value = false;
    status.value = "idle";
    if (!next?.regions.length) return;
    const request = new AbortController();
    onCleanup(() => request.abort());
    const options = { signal: request.signal, retry: 0 as const, timeout: 10_000 };
    status.value = "loading";
    const { bounds, centerX, centerZ, ids, snapshot, start } = next;
    // Query regions separately so an unsynced region cannot hide available nodes.
    const pages = await Promise.allSettled(
      next.regions.map((region) =>
        $fetch<AtlasResourcesResponse>(`${base}resources`, {
          ...options,
          cache: "no-cache",
          query: { ...bounds, centerX, centerZ, ids: ids.join(","), regions: String(region) },
        }),
      ),
    );
    if (request.signal.aborted) return;
    const available = pages.flatMap((page) => (page.status === "fulfilled" ? [page.value] : []));
    if (!available.length) {
      status.value = "error";
      results.value = [];
      return;
    }

    const previousRoutes = new Map(
      results.value.filter(({ path }) => path).map((row) => [row.key, row]),
    );
    const nearest = new Map<string, NearbyResource>();
    for (const { nodes } of available) {
      for (const [x, z, id] of nodes) {
        const key = `${id}:${x}:${z}`;
        const point = smallHexCenter(x, z);
        const distance = measureAtlasDistance(start, point);
        if (distance > radius) continue;
        nearest.set(
          key,
          previousRoutes.get(key) ?? {
            key,
            id,
            point,
            distance,
            seconds: distance / ATLAS_WALK_SPEED,
          },
        );
      }
    }
    const closest = [...nearest.values()].sort((a, b) => a.distance - b.distance).slice(0, limit);
    results.value = closest;
    status.value = available.length === pages.length ? "ready" : "partial";
    if (!snapshot.terrainRouting) return;
    routing.value = closest.some(({ path }) => !path);
    for (const row of closest) {
      if (request.signal.aborted) return;
      if (row.path) continue;
      try {
        const route = await $fetch<AtlasRoute>(`${base}${snapshot.version}/route`, {
          ...options,
          query: { x: start[0], z: start[1], to_x: row.point[0], to_z: row.point[1] },
        });
        if (request.signal.aborted) return;
        if (route.status === "found") {
          results.value = results.value.map((result) =>
            result.key === row.key
              ? { ...row, path: route.points, seconds: route.seconds }
              : result,
          );
        }
      } catch {
        // Keep the labeled straight-line estimate if terrain routing is unavailable.
      }
    }
    if (!request.signal.aborted) routing.value = false;
  });

  return { origin, lines, lineTarget, type, results, status, routing, invalidate };
}
