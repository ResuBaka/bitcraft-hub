import { expect, test } from "bun:test";
import Collection from "ol/Collection.js";
import type OlMap from "ol/Map.js";
import Observable from "ol/Observable.js";
import View from "ol/View.js";
import type VectorLayer from "ol/layer/Vector.js";
import type { State } from "ol/render.js";
import type Style from "ol/style/Style.js";
import type { AtlasRoadsResponse, roadTileQuery } from "../app/utils/atlasRoads";
import { createAtlasRoadsOverlay, type AtlasRoadsStatus } from "../app/utils/atlasRoadsOverlay";
import { smallHexCenter } from "../app/utils/worldMap";

type Query = ReturnType<typeof roadTileQuery>;
function mapAt(x: number, z: number, resolution = 1) {
  const view = new View({ center: smallHexCenter(x, z), resolution });
  const layers = new Collection<VectorLayer>();
  const map = Object.assign(new Observable(), {
    getLayers: () => layers,
    getView: () => view,
    getSize: () => [100, 100],
  }) as unknown as OlMap;
  const controller = new AbortController();
  const features = () => layers.item(0).getSource()!.getFeatures();
  return { view, map, controller, features };
}

const paved: AtlasRoadsResponse = { runs: [[84, 85, 84, 7]], tiers: { 7: 2 }, truncated: false };

test.each([
  ["truncated", 1],
  ["overview", 4],
] as const)(
  "paving keeps the %s frame until the replacement exact tiles arrive",
  async (limitedStatus, scale) => {
    const { view, map, controller, features } = mapAt(84, 84, 2);
    const loaded = Promise.withResolvers<void>();
    const zoomed = Promise.withResolvers<void>();
    const exact = Promise.withResolvers<AtlasRoadsResponse>();
    const requests: Query[] = [];
    const { refresh, tileAt } = createAtlasRoadsOverlay(
      map,
      0,
      controller.signal,
      () => true,
      (status) => {
        if (status === limitedStatus) loaded.resolve();
        if (status === "ready") zoomed.resolve();
      },
      async (query) => {
        requests.push(query);
        if (requests.length > 1) return exact.promise;
        return {
          runs: [[84 / scale, 84 / scale, 84 / scale, 7]],
          tiers: { 7: 2 },
          truncated: limitedStatus === "truncated",
          scale,
        };
      },
    );
    try {
      refresh();
      await loaded.promise;
      expect(requests).toHaveLength(1);
      expect(requests[0]!.overview).toBe(true);
      const old = features()[0]!;
      expect((old.getStyle() as Style).getRenderer()).toBeFunction();
      const planks = { name: "Planked Road", tier: 2 };
      expect(tileAt(...smallHexCenter(84, 84))).toEqual(scale > 1 ? undefined : planks);

      view.setResolution(1);
      refresh();
      expect(features()[0]).toBe(old);
      expect(requests).toHaveLength(2);
      expect(requests[1]!.maxX).toBeLessThan(requests[0]!.maxX);
      exact.resolve(paved);
      await zoomed.promise;
      expect(features()[0]).not.toBe(old);
      expect(tileAt(...smallHexCenter(85, 84))).toEqual(planks);
    } finally {
      controller.abort();
    }
  },
);

test("panning into a prefetched section or back to a recent one reuses the rendered paths", async () => {
  const { view, map, controller, features } = mapAt(84, 84);
  const loaded = Promise.withResolvers<void>();
  const neighbor = Promise.withResolvers<void>();
  const requests: Query[] = [];
  const { refresh, tileAt } = createAtlasRoadsOverlay(
    map,
    0,
    controller.signal,
    () => true,
    (status) => {
      if (status === "ready") loaded.resolve();
    },
    async (query) => {
      requests.push(query);
      if (query.minX > 0) {
        neighbor.resolve();
        return { runs: [[134, 135, 84, 7]], truncated: false };
      }
      return paved;
    },
  );
  try {
    refresh();
    await loaded.promise;
    const original = features()[0]!;
    view.setResolution(0.25);
    refresh();
    expect(features()[0]).toBe(original);
    expect(requests).toHaveLength(1);
    view.setResolution(1);
    // The eastern section starts at 128; the screen still ends before it.
    view.setCenter(smallHexCenter(114, 84));
    refresh();
    await neighbor.promise;
    await Promise.resolve();
    expect(features()).toContain(original);
    view.setCenter(smallHexCenter(164, 84));
    refresh();
    expect(tileAt(...smallHexCenter(134, 84))?.name).toBe("Planked Road");
    view.setCenter(smallHexCenter(84, 84));
    refresh();
    expect(features()).toContain(original);
    expect(requests).toHaveLength(2);
  } finally {
    controller.abort();
  }
});

test("jumps and region changes stop stale requests without blocking the new view", async () => {
  const { view, map, controller, features } = mapAt(84, 84);
  let region = "7";
  const requests: {
    signal: AbortSignal;
    query: Query;
    response: ReturnType<typeof Promise.withResolvers<AtlasRoadsResponse>>;
  }[] = [];
  const { refresh, tileAt } = createAtlasRoadsOverlay(
    map,
    0,
    controller.signal,
    () => true,
    () => {},
    (query, signal) => {
      const response = Promise.withResolvers<AtlasRoadsResponse>();
      requests.push({ query, signal, response });
      return response.promise;
    },
    () => region,
  );
  try {
    refresh();
    view.setCenter(smallHexCenter(596, 84));
    refresh();
    expect(requests[0]!.signal.aborted).toBe(true);
    expect(requests[1]!.query.minX).toBeGreaterThan(500);
    region = "8";
    refresh();
    expect(requests[1]!.signal.aborted).toBe(true);
    expect(requests[2]!.query.regions).toBe("8");
    requests[2]!.response.resolve({ runs: [], truncated: false });
    requests[1]!.response.resolve({ runs: [[596, 597, 84, 7]], truncated: false });
    requests[0]!.response.resolve(paved);
    await Promise.resolve();
    expect(features()).toHaveLength(0);
    expect(tileAt(...smallHexCenter(596, 84))).toBeUndefined();
  } finally {
    controller.abort();
  }
});

test("retry recovers a failed tile without clearing adjacent paving", async () => {
  const { map, controller } = mapAt(126, 84);
  const failed = Promise.withResolvers<void>();
  const ready = Promise.withResolvers<void>();
  const statuses: AtlasRoadsStatus[] = [];
  let attempts = 0;
  const { refresh, tileAt } = createAtlasRoadsOverlay(
    map,
    0,
    controller.signal,
    () => true,
    (status) => {
      statuses.push(status);
      if (status === "error") failed.resolve();
      if (status === "ready") ready.resolve();
    },
    async (query) => {
      if (query.minX > 0 && ++attempts === 1) throw Error("offline");
      return query.minX > 0 ? { runs: [[130, 130, 84, 7]], truncated: false } : paved;
    },
  );
  try {
    refresh();
    await failed.promise;
    await Promise.resolve();
    expect(tileAt(...smallHexCenter(84, 84))?.name).toBe("Planked Road");
    refresh(true);
    await ready.promise;
    expect(statuses.at(-1)).toBe("ready");
    expect(tileAt(...smallHexCenter(130, 84))?.name).toBe("Planked Road");
  } finally {
    controller.abort();
  }
});

test("an identical refresh keeps the browser preview's drawn features", async () => {
  const { map, controller, features } = mapAt(84, 84);
  const fresh = Promise.withResolvers<AtlasRoadsResponse>();
  const { refresh } = createAtlasRoadsOverlay(
    map,
    0,
    controller.signal,
    () => true,
    () => {},
    (_query, _signal, preview) => {
      preview?.(paved);
      return fresh.promise;
    },
  );
  try {
    refresh();
    const original = features()[0]!;
    expect(original).toBeDefined();
    fresh.resolve(structuredClone(paved));
    await fresh.promise;
    expect(features()[0]).toBe(original);
  } finally {
    controller.abort();
  }
});

test("exact paths retain palette, saturation and zoom-dependent shared hex borders", async () => {
  const { map, controller, features } = mapAt(84, 84);
  const loaded = Promise.withResolvers<void>();
  let saturation = 1;
  let palette: Partial<Record<number, string>> = {};
  const { refresh } = createAtlasRoadsOverlay(
    map,
    0,
    controller.signal,
    () => true,
    (status) => {
      if (status === "ready") loaded.resolve();
    },
    async () => paved,
    undefined,
    () => saturation,
    () => palette,
  );
  // Bun has no canvas. Record the paths passed to the renderer across frames.
  class Path {
    segments = 0;
    moveTo() {}
    lineTo() {
      this.segments++;
    }
    closePath() {}
  }
  const previous = globalThis.Path2D;
  globalThis.Path2D = Path as unknown as typeof Path2D;
  try {
    refresh();
    await loaded.promise;
    const draw = (features()[0]!.getStyle() as Style).getRenderer()!;
    const strokes: Path[] = [];
    const context = {
      fillStyle: "",
      save() {},
      restore() {},
      beginPath() {},
      rect() {},
      clip() {},
      translate() {},
      scale() {},
      fill() {},
      stroke(path: Path) {
        strokes.push(path);
      },
    };
    const paint = (resolution: number) => {
      strokes.length = 0;
      draw(
        [
          [
            [0, 0],
            [64, 0],
            [64, 64],
            [0, 64],
            [0, 0],
          ],
        ],
        { context, resolution } as unknown as State,
      );
      return context.fillStyle;
    };
    const standard = paint(2);
    expect(strokes).toHaveLength(1);
    const fill = strokes[0]!;
    saturation = 1.25;
    expect(paint(2)).not.toBe(standard);
    saturation = 1;
    palette = { 7: "#FF00FF" };
    expect(paint(1)).toBe("#FF00FF");
    expect(strokes[0]).toBe(fill);
    expect(strokes[1]!.segments).toBe(11);
    const edges = strokes[1]!;
    palette = {};
    expect(paint(0.2)).toBe(standard);
    expect(strokes[1]).toBe(edges);
  } finally {
    controller.abort();
    if (previous) globalThis.Path2D = previous;
    else Reflect.deleteProperty(globalThis, "Path2D");
  }
});
