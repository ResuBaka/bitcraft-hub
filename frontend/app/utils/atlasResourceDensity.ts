import { getRenderPixel } from "ol/render.js";
import type RenderEvent from "ol/render/Event.js";
import { apply } from "ol/transform.js";
import {
  atlasResourceColor,
  clusterCellSize,
  resourceClusterCenter,
  type AtlasResourceClustersResponse,
  type AtlasResourceColors,
} from "./atlasResources";
import type { ClaimDetailBounds } from "./claimMapDetails";
import { SMALL_HEX_ROW_HEIGHT, SMALL_HEX_WIDTH } from "./worldMap";

// Paint a soft footprint from the original sample centers, independently of
// which labels fit. Cache in world space so panning just draws one bitmap.
export function resourceDensity(
  samples: AtlasResourceClustersResponse["clusters"],
  bounds: ClaimDetailBounds & { level: number },
) {
  const { minX, minZ, maxX, maxZ, level } = bounds;
  const size = clusterCellSize(level);
  const cellWidth = size * SMALL_HEX_WIDTH;
  const cellHeight = size * SMALL_HEX_ROW_HEIGHT;
  const west = (minX - 2) * cellWidth;
  const north = (maxZ + 3) * cellHeight;
  const east = (maxX + 3) * cellWidth;
  const south = (minZ - 2) * cellHeight;
  let texture: HTMLCanvasElement | undefined;
  let palette: AtlasResourceColors | undefined;

  function paint(colors: AtlasResourceColors) {
    const canvas = document.createElement("canvas");
    const scale = 10 / cellHeight;
    canvas.width = Math.ceil((east - west) * scale);
    canvas.height = Math.ceil((north - south) * scale);
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    const radius = 12;
    const stamps = new Map<number, HTMLCanvasElement>();
    for (const sample of samples) {
      const [, , count, id] = sample;
      let stamp = stamps.get(id);
      if (!stamp) {
        stamp = document.createElement("canvas");
        stamp.width = stamp.height = radius * 2;
        const brush = stamp.getContext("2d");
        if (!brush) return;
        const color = atlasResourceColor(id, colors);
        const gradient = brush.createRadialGradient(radius, radius, 0, radius, radius, radius);
        gradient.addColorStop(0, color);
        gradient.addColorStop(0.5, color + "66");
        gradient.addColorStop(1, color + "00");
        brush.fillStyle = gradient;
        brush.fillRect(0, 0, stamp.width, stamp.height);
        stamps.set(id, stamp);
      }
      const [x, z] = resourceClusterCenter(sample, level);
      const strength = Math.min(1, Math.log1p(count) / Math.log1p(30 * 4 ** level));
      const r = radius * (0.65 + 0.35 * strength);
      ctx.globalAlpha = 0.04 + 0.08 * strength;
      ctx.drawImage(
        stamp,
        ((x - west) / (east - west)) * canvas.width - r,
        ((north - z) / (north - south)) * canvas.height - r,
        2 * r,
        2 * r,
      );
    }
    return canvas;
  }

  return (event: RenderEvent, colors: AtlasResourceColors) => {
    const { frameState, context } = event;
    if (!frameState || !context || !("drawImage" in context) || !samples.length) return;
    if (!texture || palette !== colors) {
      texture = paint(colors);
      palette = colors;
    }
    if (!texture) return;
    const pixel = (x: number, z: number) =>
      getRenderPixel(event, apply(frameState.coordinateToPixelTransform, [x, z]));
    const [left, top] = pixel(west, north);
    const [right, bottom] = pixel(east, south);
    context.drawImage(texture, left!, top!, right! - left!, bottom! - top!);
  };
}
