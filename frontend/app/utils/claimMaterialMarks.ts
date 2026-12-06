// Small, low-contrast marks for the close-up planner canvas. Material color
// remains the primary cue, including when a player uses a custom palette.
import { PAVING_FAMILIES } from "./pavingPreviewCatalog";

const brick = new Path2D("M-18 -9H18 M-18 2H18 M-18 13H18 M-6 -19V-9 M8 -9V2 M-6 2V13 M8 13V20");
const planks = new Path2D("M-19 -9H19 M-19 2H19 M-19 13H19 M-8 -7H2 M4 5H13");
const stone = new Path2D("M-18 -8H18 M-18 9H18 M-5 -20V-8 M8 -8V9 M-5 9V20");
const furrows = new Path2D(
  "M-21 -2L-2 -21 M-21 7L7 -21 M-21 16L16 -21 M-17 21L21 -17 M-8 21L21 -8 M1 21L21 1",
);
const gravel = new Path2D("M-10 -6l2 -1 M4 -10l1 1 M7 4l2 -1 M-5 8l2 1");
export const waterRipples = new Path2D("M-11 -5q3 -2 6 0t6 0 M2 7q3 -2 6 0");

export const pavingMarks = new Map<number, Path2D>([[353777737, furrows]]);
const familyMarks: Record<keyof typeof PAVING_FAMILIES, Path2D> = {
  "Decorative Wood Paving": planks,
  "Wood Paving": planks,
  "Plank Road": planks,
  "Decorative Brick Road": brick,
  "Brick Road": brick,
  Gravel: gravel,
  Cobblestone: brick,
  "Stone Tile": stone,
};
for (const family of Object.keys(familyMarks) as (keyof typeof PAVING_FAMILIES)[]) {
  for (const id of PAVING_FAMILIES[family]) pavingMarks.set(id, familyMarks[family]);
}
for (const id of [2, 3, 4, 5, 6]) pavingMarks.set(id, brick);
for (const id of [7, 8, 9, 10, 11]) pavingMarks.set(id, planks);
