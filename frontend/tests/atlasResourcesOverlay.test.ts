import { expect, test } from "bun:test";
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
