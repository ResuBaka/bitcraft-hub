import { afterEach, beforeEach, describe, expect, jest, test } from "bun:test";
import Collection from "ol/Collection.js";
import type OlMap from "ol/Map.js";
import Observable from "ol/Observable.js";
import View from "ol/View.js";
import type VectorLayer from "ol/layer/Vector.js";
import type { Circle as CircleStyle, Style } from "ol/style.js";
import { createAtlasMarkerScale } from "../app/utils/atlasMarkerScale";
import { atlasResourceColor, type AtlasResourcesResponse } from "../app/utils/atlasResources";
import { createAtlasResourcesOverlay } from "../app/utils/atlasResourcesOverlay";
import { smallHexCenter } from "../app/utils/worldMap";

describe("resource request pacing", () => {
  let controller: AbortController;
  beforeEach(() => {
    jest.useFakeTimers();
    controller = new AbortController();
  });
  afterEach(() => {
    controller.abort();
    jest.useRealTimers();
  });

  async function advance(ms: number) {
    if (ms) jest.advanceTimersByTime(ms);
    // Let the response and its finally handler settle at this clock time.
    await new Promise<void>((resolve) => setImmediate(resolve));
  }

  function setup(
    fetchNodes: Parameters<typeof createAtlasResourcesOverlay>[6],
    fetchClusters: Parameters<typeof createAtlasResourcesOverlay>[7] = async () => ({
      clusters: [],
      partial: false,
    }),
  ) {
    const view = new View({ center: smallHexCenter(100, 100), resolution: 2 });
    const layers = new Collection<VectorLayer>();
    const map = Object.assign(new Observable(), {
      getLayers: () => layers,
      getView: () => view,
      getSize: () => [120, 120],
    }) as unknown as OlMap;
    const settings = { enabled: true, ids: [12], disabledRegions: new Set<number>() };
    const overlay = createAtlasResourcesOverlay(
      map,
      0,
      [{ id: 7, x: 0, z: 0, width: 100, height: 20, chunks: 1 }],
      controller.signal,
      () => settings,
      () => {},
      fetchNodes,
      fetchClusters,
    );
    return { ...overlay, settings, view, layers };
  }

  test("moveend advances a queued drag request and fetches only the final area", async () => {
    const centers: number[] = [];
    const { refresh, view } = setup(async ({ centerX }) => {
      centers.push(centerX);
      return { nodes: [], truncated: false };
    });
    refresh();
    await advance(7);
    view.beginInteraction();
    view.setCenter(smallHexCenter(400, 100));
    await advance(40);
    view.setCenter(smallHexCenter(800, 100));
    view.endInteraction();
    refresh();
    expect(centers).toEqual([100]);
    await advance(33);
    expect(centers).toEqual([100, 800]);
    await advance(250);
    expect(centers).toHaveLength(2);
  });

  test("rapid filter changes share the budget and discard superseded data", async () => {
    const ids: string[] = [];
    const first = Promise.withResolvers<AtlasResourcesResponse>();
    const { refresh, settings, layers } = setup(async (query, _, preview) => {
      ids.push(query.ids);
      if (ids.length === 1) {
        preview?.({ nodes: [[100, 100, 12]], truncated: false });
        return first.promise;
      }
      return { nodes: [[100, 100, Number(query.ids)]], truncated: false };
    });
    refresh();
    const layer = layers.item(0);
    expect(layer.getVisible()).toBe(true);
    await advance(5);
    settings.ids = [13];
    refresh();
    first.resolve({ nodes: [[100, 100, 12]], truncated: false });
    await advance(5);
    expect(layer.getVisible()).toBe(false);
    expect(layer.getSource()!.getFeatures()).toHaveLength(0);
    settings.ids = [14];
    refresh();
    await advance(70);
    expect(ids).toEqual(["12", "14"]);
    expect(layer.getSource()!.getFeatures()[0]!.get("resourceId")).toBe(14);

    for (let id = 15; id <= 24; id++) {
      settings.ids = [id];
      refresh();
      await advance(16);
    }
    expect(ids).toEqual(["12", "14", "24"]);
    settings.ids = [25];
    refresh();
    settings.disabledRegions = new Set([7]);
    refresh();
    await advance(500);
    expect(ids).toHaveLength(3);
    expect(layer.getVisible()).toBe(false);
  });

  test("held drag and zoom share a bounded cadence across nodes and clusters", async () => {
    const start = Date.now();
    const times: number[] = [];
    const { refresh, view } = setup(
      async () => {
        times.push(Date.now() - start);
        return { nodes: [], truncated: false };
      },
      async () => {
        times.push(Date.now() - start);
        return { clusters: [], partial: false };
      },
    );
    refresh();
    await advance(0);
    view.beginInteraction();
    for (let frame = 1; frame <= 60; frame++) {
      view.setCenter(smallHexCenter(100 + frame * 100, 100));
      view.setResolution(frame % 3 === 0 ? 2 : 8);
      await advance(16);
    }
    expect(times).toEqual([0, 160, 320, 480, 640, 800, 960]);
  });

  test("slow responses and truncated views keep a longer interval", async () => {
    const first = Promise.withResolvers<AtlasResourcesResponse>();
    const centers: number[] = [];
    const { refresh, view } = setup(async ({ centerX }) => {
      centers.push(centerX);
      if (centers.length === 1) return first.promise;
      return { nodes: [], truncated: true };
    });
    refresh();
    await advance(100);
    // The fast interval has passed, but the pending window still overlaps.
    view.setCenter(smallHexCenter(180, 100));
    refresh();
    expect(centers).toEqual([100]);
    first.resolve({ nodes: [], truncated: false });
    await advance(0);
    view.setCenter(smallHexCenter(400, 100));
    refresh();
    await advance(99);
    expect(centers).toEqual([100]);
    await advance(1);
    expect(centers).toEqual([100, 400]);
    view.setCenter(smallHexCenter(401, 100));
    refresh();
    await advance(249);
    expect(centers).toEqual([100, 400]);
    await advance(1);
    expect(centers).toEqual([100, 400, 401]);
  });
});

test.each([true, false])(
  "new resource subscriptions load once and honor subsequent resets (fast socket: %s)",
  async (fast) => {
    const view = new View({ center: smallHexCenter(100, 100), resolution: 2 });
    const layers = new Collection<VectorLayer>();
    const map = Object.assign(new Observable(), {
      getLayers: () => layers,
      getView: () => view,
      getSize: () => [120, 120],
    }) as unknown as OlMap;
    const controller = new AbortController();
    const initial = Promise.withResolvers<AtlasResourcesResponse>();
    const started = Promise.withResolvers<void>();
    const ready = Promise.withResolvers<void>();
    const second = Promise.withResolvers<void>();
    let requests = 0;
    const { refresh, invalidate } = createAtlasResourcesOverlay(
      map,
      0,
      [{ id: 7, x: 0, z: 0, width: 20, height: 20, chunks: 1 }],
      controller.signal,
      () => ({ enabled: true, ids: [12] }),
      (status) => {
        if (status === "ready") ready.resolve();
      },
      async () => {
        if (++requests === 1) {
          started.resolve();
          return initial.promise;
        }
        second.resolve();
        return { nodes: [], truncated: false };
      },
      async () => ({ clusters: [], partial: false }),
    );
    try {
      refresh(true);
      refresh(); // a moveend event before the socket is ready
      expect(requests).toBe(0);
      if (fast) {
        invalidate();
        expect(requests).toBe(1);
      }
      await started.promise;
      if (!fast) invalidate(); // a late reset must revalidate the in-flight response
      initial.resolve({ nodes: [[100, 100, 12]], truncated: false });
      if (fast) {
        await ready.promise;
        await Bun.sleep(300);
        expect(requests).toBe(1);
        invalidate(); // reconnect
      }
      await second.promise;
      expect(requests).toBe(2);
    } finally {
      controller.abort();
    }
  },
);

test.each([2, 8])(
  "revalidation keeps identical resource geometry at resolution %d",
  async (resolution) => {
    const view = new View({ center: smallHexCenter(100, 100), resolution });
    const layers = new Collection<VectorLayer>();
    const map = Object.assign(new Observable(), {
      getLayers: () => layers,
      getView: () => view,
      getSize: () => [120, 120],
    }) as unknown as OlMap;
    const controller = new AbortController();
    const revalidated = Promise.withResolvers<void>();
    const fresh = Promise.withResolvers<void>();
    let complete = false;
    const { refresh } = createAtlasResourcesOverlay(
      map,
      0,
      [{ id: 7, x: 0, z: 0, width: 20, height: 20, chunks: 1 }],
      controller.signal,
      () => ({ enabled: true, ids: [12] }),
      (status) => {
        if (complete && (status === "ready" || status === "clusters")) revalidated.resolve();
      },
      async (_, __, preview) => {
        preview?.({ nodes: [[100, 100, 12]], truncated: true });
        await fresh.promise;
        return { nodes: [[100, 100, 12]], truncated: false };
      },
      async (_, __, preview) => {
        preview?.({ clusters: [[2, 2, 8, 12, 208, 100]], partial: true });
        await fresh.promise;
        return { clusters: [[2, 2, 8, 12, 208, 100]], partial: false };
      },
    );
    try {
      refresh();
      const layer = layers.item(resolution === 2 ? 0 : 1);
      const feature = layer.getSource()!.getFeatures()[0];
      expect(feature).toBeDefined();
      complete = true;
      fresh.resolve();
      await revalidated.promise;
      expect(layer.getSource()!.getFeatures()[0]).toBe(feature);
    } finally {
      controller.abort();
    }
  },
);

test("matching live changes refresh a stationary resource view and keep its previous frame until ready", async () => {
  const view = new View({ center: smallHexCenter(100, 100), resolution: 2 });
  const layers = new Collection<VectorLayer>();
  const map = Object.assign(new Observable(), {
    getLayers: () => layers,
    getView: () => view,
    getSize: () => [120, 120],
  }) as unknown as OlMap;
  const controller = new AbortController();
  const loaded = Promise.withResolvers<void>();
  const requested = Promise.withResolvers<void>();
  const response = Promise.withResolvers<AtlasResourcesResponse>();
  let requests = 0;
  const { refresh, invalidate } = createAtlasResourcesOverlay(
    map,
    0,
    [{ id: 7, x: 0, z: 0, width: 20, height: 20, chunks: 1 }],
    controller.signal,
    () => ({ enabled: true, ids: [12] }),
    (status) => {
      if (status === "ready") loaded.resolve();
    },
    async () => {
      if (++requests === 1) return { nodes: [[100, 100, 12]], truncated: false };
      requested.resolve();
      return response.promise;
    },
    async () => ({ clusters: [], partial: false }),
  );
  try {
    refresh();
    await loaded.promise;
    const layer = layers.item(0);
    const first = layer.getSource();
    invalidate([
      { region: 8, areas: null },
      { region: 7, areas: { 99: [100, 100, 100, 100], 12: [900, 900, 900, 900] } },
    ]);
    await Bun.sleep(300);
    expect(requests).toBe(1);
    invalidate([{ region: 7, areas: { 12: [100, 100, 100, 100] } }]);
    await requested.promise;
    expect(layer.getSource()).toBe(first);
    expect(layer.getVisible()).toBe(true);
    const replaced = Promise.withResolvers<void>();
    layer.once("change:source", () => replaced.resolve());
    response.resolve({ nodes: [], truncated: false });
    await replaced.promise;
    expect(layer.getSource()!.getFeatures()).toHaveLength(0);
  } finally {
    controller.abort();
  }
});

test("close-up resource nodes stay visible while a pan fetches the next area", async () => {
  const view = new View({ center: smallHexCenter(100, 100), resolution: 8 });
  const layers = new Collection<VectorLayer>();
  const map = Object.assign(new Observable(), {
    getLayers: () => layers,
    getView: () => view,
    getSize: () => [120, 120],
  }) as unknown as OlMap;
  const controller = new AbortController();
  const clustersReady = Promise.withResolvers<void>();
  const detailReady = Promise.withResolvers<void>();
  const panStarted = Promise.withResolvers<void>();
  const panResponse = Promise.withResolvers<AtlasResourcesResponse>();
  let detailRequests = 0;
  let enabled = true;
  let ids = [12];
  const scale = createAtlasMarkerScale(1);
  const { refresh, setColors } = createAtlasResourcesOverlay(
    map,
    0,
    [{ id: 7, x: 0, z: 0, width: 20, height: 20, chunks: 1 }],
    controller.signal,
    () => ({ enabled, ids }),
    (status) => {
      if (status === "clusters") clustersReady.resolve();
      if (status === "ready") detailReady.resolve();
    },
    async () => {
      if (++detailRequests === 1) {
        return { nodes: [[100, 100, 12]], truncated: false };
      }
      panStarted.resolve();
      return panResponse.promise;
    },
    async () => ({ clusters: [[1, 1, 10, 12]], partial: false }),
    scale,
  );
  try {
    refresh();
    await clustersReady.promise;
    const [detail, clusters] = layers.getArray();
    expect(clusters!.getVisible()).toBe(true);
    const badge = clusters!.getSource()!.getFeatures()[0]!.getStyle() as Style;
    const fill = (style: Style) => (style.getImage() as CircleStyle).getFill()?.getColor();
    expect(fill(badge)).toBe(atlasResourceColor(12));
    setColors({ 12: "#003366" });
    expect(fill(badge)).toBe("#003366");
    expect(badge.getText()?.getFill()?.getColor()).toBe("#ffffff");
    scale.set(1.5);
    expect(badge.getImage()?.getScale()).toBe(1.5);
    expect(badge.getText()?.getScale()).toBe(1.5);
    view.setResolution(2);
    refresh();
    await detailReady.promise;
    const firstFrame = detail!.getSource();
    expect(firstFrame!.getFeatures()).toHaveLength(1);
    expect(detail!.getVisible()).toBe(true);
    const dot = () => detail!.getStyleFunction()!(firstFrame!.getFeatures()[0]!, 2) as Style;
    expect(fill(dot())).toBe("#003366");
    expect(dot().getImage()?.getScale()).toBe(1.5);
    scale.set(1);
    expect(dot().getImage()?.getScale()).toBe(1);
    setColors({});
    expect(fill(dot())).toBe(atlasResourceColor(12));
    expect(fill(badge)).toBe(atlasResourceColor(12));
    expect(detailRequests).toBe(1);

    view.setCenter(smallHexCenter(180, 100));
    refresh();
    await panStarted.promise;
    expect(detail!.getVisible()).toBe(true);
    expect(clusters!.getVisible()).toBe(false);
    expect(detail!.getSource()).toBe(firstFrame);
    const frameSwapped = Promise.withResolvers<void>();
    detail!.once("change:source", () => frameSwapped.resolve());
    panResponse.resolve({ nodes: [[180, 100, 12]], truncated: false });
    await frameSwapped.promise;
    expect(detail!.getVisible()).toBe(true);
    expect(detail!.getSource()).not.toBe(firstFrame);
    expect(detail!.getSource()!.getFeatures()).toHaveLength(1);

    ids = [];
    refresh();
    expect(detail!.getSource()!.getFeatures()).toHaveLength(0);
    expect(clusters!.getSource()!.getFeatures()).toHaveLength(0);
    expect(detail!.getVisible()).toBe(false);
    expect(clusters!.getVisible()).toBe(false);

    enabled = false;
    refresh();
    expect(detail!.getVisible()).toBe(false);
    expect(clusters!.getVisible()).toBe(false);
  } finally {
    controller.abort();
  }
});

test("a fractional zoom splits cached samples and clicking focuses the displayed deposit", async () => {
  const view = new View({ center: smallHexCenter(72, 72), resolution: 7 });
  const layers = new Collection<VectorLayer>();
  const map = Object.assign(new Observable(), {
    getLayers: () => layers,
    getView: () => view,
    getSize: () => [120, 120],
  }) as unknown as OlMap;
  const controller = new AbortController();
  const ready = Promise.withResolvers<void>();
  let requests = 0;
  const { refresh, zoomToCluster } = createAtlasResourcesOverlay(
    map,
    0,
    [{ id: 7, x: 0, z: 0, width: 20, height: 20, chunks: 1 }],
    controller.signal,
    () => ({ enabled: true, ids: [12] }),
    (status) => {
      if (status === "clusters") ready.resolve();
    },
    async () => ({ nodes: [], truncated: false }),
    async () => {
      requests++;
      return {
        clusters: [
          [0, 1, 10, 12],
          [2, 1, 1, 12],
        ],
        partial: false,
      };
    },
  );
  try {
    refresh();
    await ready.promise;
    const source = layers.item(1).getSource()!;
    const patches = source.getFeatures();
    expect(patches).toHaveLength(1);
    expect(patches[0]!.get("count")).toBe(11);
    view.setResolution(5);
    refresh();
    expect(source.getFeatures()).toHaveLength(2);
    expect(requests).toBe(1);
    const single = source.getFeatures().find((f) => f.get("count") === 1)!;
    expect((single.getStyle() as Style).getText()).toBeNull();

    let target: { center?: number[]; resolution?: number } | undefined;
    view.animate = (options) => {
      if (typeof options !== "function") target = options;
    };
    zoomToCluster(patches[0]!.get("cluster"));
    expect(target?.center).toEqual(patches[0]!.getGeometry().getCoordinates());
    expect(target?.resolution).toBeLessThan(5);
  } finally {
    controller.abort();
  }
});

test("zooming into a capped view refetches the smaller area around the camera", async () => {
  const view = new View({ center: smallHexCenter(152, 138), resolution: 3 });
  const layers = new Collection<VectorLayer>();
  const map = Object.assign(new Observable(), {
    getLayers: () => layers,
    getView: () => view,
    getSize: () => [120, 120],
  }) as unknown as OlMap;
  const controller = new AbortController();
  const capped = Promise.withResolvers<void>();
  const ready = Promise.withResolvers<void>();
  const queries: { minX: number; maxX: number; centerX: number; centerZ: number }[] = [];
  const { refresh } = createAtlasResourcesOverlay(
    map,
    0,
    [{ id: 7, x: 0, z: 0, width: 20, height: 20, chunks: 1 }],
    controller.signal,
    () => ({ enabled: true, ids: [12] }),
    (status) => {
      if (status === "truncated") capped.resolve();
      if (status === "ready") ready.resolve();
    },
    async (query) => {
      queries.push(query);
      return { nodes: [[152, 138, 12]], truncated: queries.length === 1 };
    },
    async () => ({ clusters: [], partial: false }),
  );
  try {
    refresh();
    await capped.promise;
    expect(queries).toHaveLength(1);
    expect(queries[0]).toMatchObject({ centerX: 152, centerZ: 138 });

    view.setResolution(1);
    refresh();
    await ready.promise;
    expect(queries).toHaveLength(2);
    expect(queries[1]).toMatchObject({ centerX: 152, centerZ: 138 });
    expect(queries[1]!.minX).toBeGreaterThan(queries[0]!.minX);
    expect(queries[1]!.maxX).toBeLessThan(queries[0]!.maxX);
  } finally {
    controller.abort();
  }
});
