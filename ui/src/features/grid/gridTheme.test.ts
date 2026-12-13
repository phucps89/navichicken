import { describe, expect, it } from "vitest";
import { contrastRatio } from "@/lib/contrast";
import { BODY_FONT_SIZE, DARK_THEME, MARKER_COLORS, markerTheme, markerWidth } from "./gridTheme";

describe("row-number margin", () => {
  it("contrast is computed as WCAG defines it", () => {
    expect(contrastRatio("#000000", "#ffffff")).toBeCloseTo(21, 5);
    expect(contrastRatio("#777777", "#ffffff")).toBeCloseTo(4.48, 2);
  });

  it("numbers meet WCAG AA (4.5:1) against the margin in both themes", () => {
    for (const theme of [MARKER_COLORS.light, MARKER_COLORS.dark]) {
      expect(contrastRatio(theme.text, theme.bg)).toBeGreaterThanOrEqual(4.5);
    }
    expect(markerTheme(false)).toMatchObject({ textLight: MARKER_COLORS.light.text, bgCell: MARKER_COLORS.light.bg });
    expect(markerTheme(true)).toMatchObject({ textLight: MARKER_COLORS.dark.text, bgCell: MARKER_COLORS.dark.bg });
    // The margin is set apart from the dark cells.
    expect(MARKER_COLORS.dark.bg).not.toBe(DARK_THEME.bgCell);
    // Selected rows' markers use the accent colour.
    expect(markerTheme(true).accentColor).toBe(MARKER_COLORS.dark.accent);
  });

  it("numbers use the body font size, and six digits fit", () => {
    expect(markerTheme(false).markerFontStyle).toBe(BODY_FONT_SIZE);
    // ~8px per digit at 13px plus padding: 100000 needs at least 6 × 8.
    expect(markerWidth(100_000)).toBeGreaterThanOrEqual(6 * 8 + 12);
    expect(markerWidth(5)).toBeGreaterThanOrEqual(36);
  });
});
