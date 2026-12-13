import type { Theme } from "@glideapps/glide-data-grid";

/** The app's dark theme for the grid (light is Glide's default, with the overrides below). */
export const DARK_THEME: Partial<Theme> = {
  bgCell: "#0a0a0a",
  bgCellMedium: "#171717",
  bgHeader: "#171717",
  bgHeaderHasFocus: "#262626",
  bgHeaderHovered: "#262626",
  bgBubble: "#262626",
  bgBubbleSelected: "#404040",
  bgSearchResult: "#423c24",
  borderColor: "rgba(255, 255, 255, 0.12)",
  drilldownBorder: "rgba(255, 255, 255, 0.2)",
  textDark: "#e5e5e5",
  textMedium: "#a3a3a3",
  textLight: "#a3a3a3",
  textBubble: "#e5e5e5",
  textHeader: "#d4d4d4",
  textHeaderSelected: "#0a0a0a",
  bgIconHeader: "#a3a3a3",
  fgIconHeader: "#0a0a0a",
  linkColor: "#60a5fa",
  accentColor: "#3b82f6",
  accentLight: "rgba(59, 130, 246, 0.25)",
};

/**
 * The row-number margin: readable numbers (WCAG AA, ≥ 4.5:1 against the
 * margin's background, in both themes), a background set slightly apart
 * from the cells, and selected rows' markers in the accent colour.
 */
export const MARKER_COLORS = {
  light: { text: "#52525b", bg: "#f4f4f5", accent: "#4f5dff" },
  dark: { text: "#a3a3a3", bg: "#171717", accent: "#3b82f6" },
} as const;

/** The grid's body font size: row numbers use it too (Glide's default marker font is smaller). */
export const BODY_FONT_SIZE = "13px";

export function markerTheme(dark: boolean): Partial<Theme> {
  const c = dark ? MARKER_COLORS.dark : MARKER_COLORS.light;
  return { textLight: c.text, bgCell: c.bg, accentColor: c.accent, markerFontStyle: BODY_FONT_SIZE };
}

/** Margin width: room for every row number of `rows` (6 digits: 100000) at the body font size. */
export function markerWidth(rows: number): number {
  return Math.max(36, String(Math.max(1, rows)).length * 8 + 20);
}
