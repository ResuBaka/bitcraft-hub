import type OlMap from "ol/Map.js";
import type TileQueue from "ol/TileQueue.js";

export const ATLAS_MAX_TILES_LOADING = 12;
const MOTION_TILES_PER_FRAME = 6;
const MOTION_FRAME_BUDGET_MS = 12;

export function loadAtlasTiles(
  queue: Pick<TileQueue, "isEmpty" | "getTilesLoading" | "reprioritize" | "loadMoreTiles">,
  frameTime: number,
  now: number,
) {
  if (
    now - frameTime >= MOTION_FRAME_BUDGET_MS ||
    queue.isEmpty() ||
    queue.getTilesLoading() >= ATLAS_MAX_TILES_LOADING
  )
    return;
  queue.reprioritize();
  queue.loadMoreTiles(ATLAS_MAX_TILES_LOADING, MOTION_TILES_PER_FRAME);
}

export function enableAtlasTileLoading(map: OlMap, terrainVisible: () => boolean) {
  const view = map.getView();
  map.on("postrender", ({ frameState }) => {
    if (!frameState) return;
    const moving = view.getAnimating() || view.getInteracting();

    // OpenLayers normally starts only two tiles per animation frame (or
    // none on a busy frame). Reuse its populated, prioritized queue rather
    // than starting a second set of HTTP requests. Keep this frame-state
    // integration here so other layers don't depend on the queue internals.
    if (moving && terrainVisible() && frameState.tileQueue)
      loadAtlasTiles(frameState.tileQueue, frameState.time, Date.now());
  });
}
