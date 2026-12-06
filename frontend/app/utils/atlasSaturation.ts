import { asArray } from "ol/color.js";

export function atlasColorSaturation(color: string, factor: number): string {
  if (factor === 1) return color;
  const [red = 0, green = 0, blue = 0, alpha = 1] = asArray(color);
  // Match the Canvas saturate() filter used for raster tiles.
  const luminance = 0.213 * red + 0.715 * green + 0.072 * blue;
  const channel = (value: number) =>
    Math.round(Math.min(255, Math.max(0, luminance + (value - luminance) * factor)));
  return `rgba(${channel(red)}, ${channel(green)}, ${channel(blue)}, ${alpha})`;
}
