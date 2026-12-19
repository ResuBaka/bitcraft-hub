import Feature from "ol/Feature.js";
import { asArray } from "ol/color.js";
import type { Coordinate } from "ol/coordinate.js";
import { fromExtent } from "ol/geom/Polygon.js";
import Style from "ol/style/Style.js";
import {
  roadHexBorders,
  roadRunRing,
  type RoadTile,
  roadOverviewRunRing,
  roadTileColor,
  type AtlasRoadsResponse,
  type RoadRun,
} from "./atlasRoads";
import { SMALL_HEX_WIDTH, SMALL_HEX_ROW_HEIGHT } from "./worldMap";
import { atlasColorSaturation } from "./atlasSaturation";
import type { PavingPalette } from "./pavingPalette";

export const ROAD_OVERVIEW_CHUNK_SIZE = 64;
// One extra cell for the corner test, and one for bilinear filtering.
const margin = 2;
const textureWidth = (ROAD_OVERVIEW_CHUNK_SIZE + 2) * 2;

type OverviewChunk = {
  x: number;
  z: number;
  runs: RoadRun[];
};

export function roadOverviewChunks(runs: readonly RoadRun[]): OverviewChunk[] {
  const size = ROAD_OVERVIEW_CHUNK_SIZE;
  const chunks = new Map<string, OverviewChunk>();
  for (const [first, last, z, type] of runs) {
    // Include neighboring pixels on each side so interpolation is continuous
    // across chunk edges, including where paving meets empty land.
    for (let cz = Math.floor((z - margin) / size); cz <= Math.floor((z + margin) / size); cz++) {
      for (
        let cx = Math.floor((first - margin) / size);
        cx <= Math.floor((last + margin) / size);
        cx++
      ) {
        const key = `${cx},${cz}`;
        let chunk = chunks.get(key);
        if (!chunk) {
          chunk = { x: cx * size, z: cz * size, runs: [] };
          chunks.set(key, chunk);
        }
        chunk.runs.push([
          Math.max(first, chunk.x - margin),
          Math.min(last, chunk.x + size + margin - 1),
          z,
          type,
        ]);
      }
    }
  }
  return [...chunks.values()];
}

export function roadOverviewPixels(
  { x: west, z: south, runs }: OverviewChunk,
  colorFor: (type: number | undefined) => number,
) {
  const size = ROAD_OVERVIEW_CHUNK_SIZE;
  const stride = size + 2 * margin;
  const cells = new Uint32Array(stride * stride);
  for (const [first, last, row, type] of runs) {
    // The north edge of the chunk is the top of the image.
    const offset = (south + size - 1 + margin - row) * stride + margin - west;
    cells.fill(colorFor(type), offset + first, offset + last + 1);
  }
  const pixels = new Uint32Array(textureWidth * textureWidth);
  for (let y = 0; y < size + 2; y++) {
    for (let x = 0; x < size + 2; x++) {
      const i = (y + 1) * stride + x + 1;
      const center = cells[i]!;
      const n = cells[i - stride]!;
      const s = cells[i + stride]!;
      const w = cells[i - 1]!;
      const e = cells[i + 1]!;
      const p = 2 * (y * textureWidth + x);
      // Round the outside of stair steps using Scale2x on the coverage mask.
      // Keep straight paths and interior material boundaries intact.
      if (Boolean(n) !== Boolean(s) && Boolean(w) !== Boolean(e)) {
        pixels[p] = Boolean(n) === Boolean(w) ? n : center;
        pixels[p + 1] = Boolean(n) === Boolean(e) ? n : center;
        pixels[p + textureWidth] = Boolean(s) === Boolean(w) ? s : center;
        pixels[p + textureWidth + 1] = Boolean(s) === Boolean(e) ? s : center;
      } else {
        pixels[p] = pixels[p + 1] = center;
        pixels[p + textureWidth] = pixels[p + textureWidth + 1] = center;
      }
    }
  }
  return pixels;
}

// Cache paths in chunk-local coordinates. Only the four corners of each
// visible chunk need to be transformed by OpenLayers on the next pan.
function roadPaths(chunk: OverviewChunk) {
  const fills = new Map<number | undefined, Path2D>();
  const runs: RoadRun[] = chunk.runs.map(([first, last, row, type]) => [
    first - chunk.x,
    last - chunk.x,
    row - chunk.z,
    type,
  ]);
  for (const run of runs) {
    const type = run[3];
    let path = fills.get(type);
    if (!path) fills.set(type, (path = new Path2D()));
    const ring = roadRunRing(run);
    path.moveTo(ring[0]![0]!, ring[0]![1]!);
    for (let i = 1; i < ring.length; i++) path.lineTo(ring[i]![0]!, ring[i]![1]!);
    path.closePath();
  }
  let borders: Path2D | undefined;
  return (
    ctx: CanvasRenderingContext2D,
    colorFor: (type?: number) => string,
    resolution: number,
  ) => {
    ctx.lineWidth = 0.65 * resolution;
    for (const [type, path] of fills) {
      ctx.fillStyle = ctx.strokeStyle = colorFor(type);
      ctx.fill(path);
      ctx.stroke(path);
    }
    const width = SMALL_HEX_WIDTH / resolution;
    if (width < 5) return;
    if (!borders) {
      borders = new Path2D();
      for (const edge of roadHexBorders(runs)) {
        borders.moveTo(edge[0]![0]!, edge[0]![1]!);
        borders.lineTo(edge[1]![0]!, edge[1]![1]!);
      }
    }
    ctx.lineWidth = resolution * (width < 10 ? 0.6 : width < 24 ? 0.8 : 1.15);
    ctx.strokeStyle = `rgba(12,21,29,${width < 10 ? 0.16 : width < 24 ? 0.27 : 0.36})`;
    ctx.stroke(borders);
  };
}

export function roadTileFeatures(
  data: AtlasRoadsResponse,
  tile: RoadTile,
  saturation: () => number,
  palette: () => PavingPalette,
) {
  const scale = data.scale ?? 1;
  const size = ROAD_OVERVIEW_CHUNK_SIZE;
  const colors = new Map<number | undefined, string>();
  const packed = new Map<number | undefined, number>();
  let colorSaturation = saturation();
  let colorPalette = palette();
  const colorFor = (type?: number) => {
    let color = colors.get(type);
    if (!color) {
      const base =
        (type === undefined ? undefined : colorPalette[type]) ??
        roadTileColor(type, type === undefined ? undefined : data.tiers?.[type]);
      color = atlasColorSaturation(base, colorSaturation);
      colors.set(type, color);
    }
    return color;
  };
  const rgbaFor = (type?: number) => {
    let color = packed.get(type);
    if (color === undefined) {
      // Pack RGBA in native byte order, matching the ImageData view below.
      const bytes = new Uint8ClampedArray(asArray(colorFor(type)));
      bytes[3] = 255;
      color = new Uint32Array(bytes.buffer)[0]!;
      packed.set(type, color);
    }
    return color;
  };
  return roadOverviewChunks(data.runs)
    .filter(
      ({ x, z }) =>
        x * scale >= tile.minX &&
        x * scale <= tile.maxX &&
        z * scale >= tile.minZ &&
        z * scale <= tile.maxZ,
    )
    .map((chunk) => {
      const { x, z } = chunk;
      const [southwest, , northeast] = roadOverviewRunRing([x, x + size - 1, z], scale);
      const [, , top] = roadOverviewRunRing([x, x, z + size - 1], scale);
      const feature = new Feature(
        fromExtent([southwest![0]!, southwest![1]!, northeast![0]!, top![1]!]),
      );
      let paths: ReturnType<typeof roadPaths> | undefined;
      let texture: HTMLCanvasElement | undefined;
      let renderedSaturation: number | undefined;
      let renderedPalette: PavingPalette | undefined;
      feature.setStyle(
        new Style({
          renderer: (coordinates, { context, resolution }) => {
            const [ring] = coordinates as Coordinate[][];
            if (!ring) return;
            const left = Math.min(...ring.map((point) => point[0]!));
            const right = Math.max(...ring.map((point) => point[0]!));
            const top = Math.min(...ring.map((point) => point[1]!));
            const bottom = Math.max(...ring.map((point) => point[1]!));
            const width = right - left;
            const height = bottom - top;
            if (!width || !height) return;
            const factor = saturation();
            const overrides = palette();
            if (factor !== colorSaturation || overrides !== colorPalette) {
              colorSaturation = factor;
              colorPalette = overrides;
              colors.clear();
              packed.clear();
            }
            if (
              scale > 1 &&
              (!texture || factor !== renderedSaturation || overrides !== renderedPalette)
            ) {
              if (!texture) {
                texture = document.createElement("canvas");
                texture.width = texture.height = textureWidth;
              }
              const pixels = texture.getContext("2d");
              if (!pixels) return;
              const rgba = roadOverviewPixels(chunk, rgbaFor);
              const bytes = new Uint8ClampedArray(rgba.buffer);
              pixels.putImageData(new ImageData(bytes, textureWidth), 0, 0);
              renderedSaturation = factor;
              renderedPalette = overrides;
            }
            const dx = width / size;
            const dy = height / size;
            context.save();
            context.beginPath();
            // Snap the shared clip edge, not the contents, to whole pixels.
            context.rect(
              Math.round(left),
              Math.round(top),
              Math.round(right) - Math.round(left),
              Math.round(bottom) - Math.round(top),
            );
            context.clip();
            if (texture) {
              context.imageSmoothingEnabled = true;
              context.drawImage(texture, left - dx, top - dy, width + 2 * dx, height + 2 * dy);
            } else {
              context.translate(left + dx / 4, bottom - dy / 2);
              context.scale(dx / SMALL_HEX_WIDTH, -dy / SMALL_HEX_ROW_HEIGHT);
              paths ??= roadPaths(chunk);
              paths(context, colorFor, resolution);
            }
            context.restore();
          },
        }),
      );
      return feature;
    });
}
