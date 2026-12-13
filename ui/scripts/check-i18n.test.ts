import { describe, expect, it } from "vitest";
import en from "../src/i18n/en.json";
import vi from "../src/i18n/vi.json";
import { compareKeySets, flattenKeys } from "./check-i18n.ts";

describe("check-i18n", () => {
  it("i18n_key_parity", () => {
    const result = compareKeySets({ vi, en });
    expect(result.problems).toEqual([]);
    expect(result.ok).toBe(true);
  });

  it("flattens nested keys with dots", () => {
    expect(flattenKeys({ a: { b: "x", c: { d: "y" } }, e: "z" }).sort()).toEqual(["a.b", "a.c.d", "e"]);
  });

  it("reports keys missing on either side and non-string leaves", () => {
    const result = compareKeySets({
      vi: { a: "x", only_vi: "y", n: 1 },
      en: { a: "x", only_en: { deep: "z" } },
    });
    expect(result.ok).toBe(false);
    expect(result.problems).toEqual([
      "en.json is missing n",
      "en.json is missing only_vi",
      "vi.json is missing only_en.deep",
      "vi.json: n is not a non-empty string",
    ]);
  });
});
