import type { Rectangle } from "@glideapps/glide-data-grid";

/** One sorted column of a grid, by column index. */
export interface GridSort {
  col: number;
  desc: boolean;
}

/**
 * The sort after clicking `col`'s header: ascending → descending → none.
 * A plain click sorts by that column alone; with `multi` (Shift) the column
 * is added, toggled or removed, keeping the others in order.
 */
export function nextSort(current: GridSort[], col: number, multi: boolean): GridSort[] {
  const found = current.find((s) => s.col === col);
  const step: GridSort | null = !found ? { col, desc: false } : !found.desc ? { col, desc: true } : null;
  if (!multi) return step ? [step] : [];
  if (!found) return [...current, step!];
  return step ? current.map((s) => (s.col === col ? step : s)) : current.filter((s) => s.col !== col);
}

/** What clicking `col`'s header does next (tooltip). */
export function nextSortAction(current: GridSort[], col: number): "asc" | "desc" | "clear" {
  const found = current.find((s) => s.col === col);
  return !found ? "asc" : !found.desc ? "desc" : "clear";
}

// lucide icons (24×24 viewBox): ArrowUp, ArrowDown, ArrowUpDown.
const ICONS = {
  up: ["m5 12 7-7 7 7", "M12 19V5"],
  down: ["M12 5v14", "m19 12-7 7-7-7"],
  both: ["m21 16-4 4-4-4", "M17 20V4", "m3 8 4-4 4 4", "M7 4v16"],
};

const ICON_SIZE = 12;
/** Room the sort indicator takes at a header's right edge. */
export const SORT_INDICATOR_WIDTH = 30;

/**
 * Draws a header's sort indicator at its right edge: the arrow of its
 * direction and, when several columns are sorted, its position (1, 2…);
 * a faint up/down arrow on hover when the column is not sorted.
 */
export function drawSortIndicator(
  ctx: CanvasRenderingContext2D,
  rect: Rectangle,
  sort: { desc: boolean; position: number | null } | null,
  hovered: boolean,
  color: string,
) {
  if (!sort && !hovered) return;
  const paths = sort ? (sort.desc ? ICONS.down : ICONS.up) : ICONS.both;
  const x = rect.x + rect.width - ICON_SIZE - (sort?.position ? 18 : 8);
  const y = rect.y + (rect.height - ICON_SIZE) / 2;
  ctx.save();
  ctx.globalAlpha = sort ? 1 : 0.4;
  ctx.strokeStyle = color;
  ctx.fillStyle = color;
  ctx.lineWidth = 2;
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  ctx.translate(x, y);
  ctx.scale(ICON_SIZE / 24, ICON_SIZE / 24);
  for (const d of paths) ctx.stroke(new Path2D(d));
  ctx.restore();
  if (sort?.position) {
    ctx.save();
    ctx.fillStyle = color;
    ctx.font = "600 10px ui-sans-serif, system-ui, sans-serif";
    ctx.textBaseline = "middle";
    ctx.fillText(String(sort.position), x + ICON_SIZE + 3, rect.y + rect.height / 2);
    ctx.restore();
  }
}
