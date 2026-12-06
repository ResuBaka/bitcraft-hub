// Pointy-top offset grid, in logical board pixels (independent of zoom and DPR).
export const HEX_WIDTH = Math.sqrt(3) * 20;
export const HEX_OUTLINE = `M0,-20 L${HEX_WIDTH / 2},-10 V10 L0,20 L${-HEX_WIDTH / 2},10 V-10 Z`;
export function boardWidth(cols: number) {
  return Math.ceil((cols + 0.5) * HEX_WIDTH);
}
export function boardHeight(rows: number) {
  return (rows - 1) * 30 + 40;
}
export function minBoardZoom(cols: number, rows: number) {
  return 0.55 / Math.max(1, cols / 32, rows / 32);
}
export function maxBoardZoom(cols: number, rows: number) {
  return Math.max(1, cols / 32, rows / 32) * 1.5;
}

export function hexCenter(index: number, cols = 32) {
  const row = Math.floor(index / cols);
  return { x: ((index % cols) + 0.5 + (row % 2) / 2) * HEX_WIDTH, y: 20 + row * 30 };
}

export function hexAt(x: number, y: number, cols = 32, rows = 32) {
  const row = Math.floor((y - 20) / 30);
  for (const z of [row, row + 1]) {
    const col = Math.round(x / HEX_WIDTH - 0.5 - (z % 2) / 2);
    if (z < 0 || z >= rows || col < 0 || col >= cols) continue;
    const index = z * cols + col;
    const center = hexCenter(index, cols);
    const dx = Math.abs(x - center.x);
    if (dx <= HEX_WIDTH / 2 && Math.abs(y - center.y) <= 20 - dx / Math.sqrt(3)) return index;
  }
  return -1;
}

// A terrain hex is a regular hex with three times the small-hex radius. Its
// center is on the world axial lattice (3q, 3z); planner rows increase south.
export function bigHexAt(point: BrushPoint, [left, top]: readonly [number, number]) {
  const worldZ = (20 - point.y) / 30 - top;
  const north = 3 * Math.ceil(worldZ / 3);
  function closestOnRow(z: number) {
    const row = -z - top;
    const baseCol = Math.floor(z / 2) - left;
    const stagger = 0.5 + (row & 1) / 2;
    const q = Math.round((point.x / HEX_WIDTH - stagger - baseCol) / 3);
    const col = baseCol + 3 * q;
    return { col, row, x: (col + stagger) * HEX_WIDTH, y: 20 + row * 30 };
  }
  const a = closestOnRow(north),
    b = closestOnRow(north - 3);
  const distance = (center: BrushPoint) => (point.x - center.x) ** 2 + (point.y - center.y) ** 2;
  return distance(a) <= distance(b) ? a : b;
}

// Only the center and its six neighbors are wholly inside the outline.
// Each corner cuts a small tile shared by three different terrain hexes.
export function bigHexCells(center: { col: number; row: number }, cols: number, rows: number) {
  const cells: number[] = [];
  for (let row = Math.max(0, center.row - 1); row <= Math.min(rows - 1, center.row + 1); row++) {
    const sameRow = row === center.row;
    const first = sameRow ? center.col - 1 : center.col - 1 + (center.row & 1);
    const last = first + (sameRow ? 2 : 1);
    for (let col = Math.max(0, first); col <= Math.min(cols - 1, last); col++)
      cells.push(row * cols + col);
  }
  return cells;
}

export interface BrushPoint {
  x: number;
  y: number;
}

export function traceBrush(
  from: BrushPoint,
  to: BrushPoint,
  visit: (index: number, point: BrushPoint) => void,
  cols = 32,
  rows = 32,
) {
  // Pointer events can be several hexes apart on a fast drag.
  const steps = Math.max(1, Math.ceil(Math.hypot(to.x - from.x, to.y - from.y) / 6));
  for (let i = 1; i <= steps; i++) {
    const point = {
      x: from.x + ((to.x - from.x) * i) / steps,
      y: from.y + ((to.y - from.y) * i) / steps,
    };
    const index = hexAt(point.x, point.y, cols, rows);
    if (index >= 0) visit(index, point);
  }
}
