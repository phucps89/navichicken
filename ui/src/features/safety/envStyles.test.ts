import { describe, expect, it } from "vitest";
import { envStyles } from "./envStyles";

describe("envStyles", () => {
  it("envStyles_prod_is_red", () => {
    const s = envStyles("Prod");
    expect(s.color).toMatch(/\bbg-red-/);
    expect(s.border).toMatch(/\bborder-red-/);
    expect(s.label).toBe("env.prod");
  });

  it("gives every environment its own colour and label", () => {
    expect(envStyles("Staging").color).toMatch(/orange/);
    expect(envStyles("Dev").color).toMatch(/green/);
    expect(envStyles("Other").color).toMatch(/gray/);
    const labels = (["Dev", "Staging", "Prod", "Other"] as const).map((e) => envStyles(e).label);
    expect(new Set(labels).size).toBe(4);
  });
});
