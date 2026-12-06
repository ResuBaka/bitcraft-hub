export type PavingPalette = Partial<Record<number, string>>;
export const EMPTY_PAVING_PALETTE: Readonly<PavingPalette> = Object.freeze({});
export const MAX_PAVING_PALETTE_BYTES = 64 * 1024;

export function parsePavingPalette(text: string): PavingPalette {
  const data: unknown = JSON.parse(text);
  if (!data || typeof data !== "object" || Array.isArray(data)) {
    throw new Error("Expected a JSON object mapping tile IDs to hex colors.");
  }
  const palette: PavingPalette = {};
  for (const [key, color] of Object.entries(data)) {
    const id = Number(key);
    if (!Number.isInteger(id) || id < -2147483648 || id > 2147483647 || String(id) !== key) {
      throw new Error(`Invalid paving tile ID: ${key}`);
    }
    if (typeof color !== "string" || !/^#[0-9a-f]{6}$/i.test(color)) {
      throw new Error(`Tile ${key} needs a color in #RRGGBB format.`);
    }
    palette[id] = color.toUpperCase();
  }
  return palette;
}
