import { describe, expect, it } from "vitest";
import { nextSort, nextSortAction } from "./sorting";

describe("header sort", () => {
  it("a click cycles ascending → descending → none, by that column alone", () => {
    let sort = nextSort([], 2, false);
    expect(sort).toEqual([{ col: 2, desc: false }]);
    sort = nextSort(sort, 2, false);
    expect(sort).toEqual([{ col: 2, desc: true }]);
    expect(nextSort(sort, 2, false)).toEqual([]);
    // Another column replaces it.
    expect(nextSort([{ col: 2, desc: true }, { col: 0, desc: false }], 1, false)).toEqual([{ col: 1, desc: false }]);
  });

  it("Shift+click adds, toggles and removes a column, keeping the others in order", () => {
    let sort = nextSort([{ col: 0, desc: false }], 3, true);
    expect(sort).toEqual([{ col: 0, desc: false }, { col: 3, desc: false }]);
    sort = nextSort(sort, 0, true);
    expect(sort).toEqual([{ col: 0, desc: true }, { col: 3, desc: false }]);
    sort = nextSort(sort, 0, true);
    expect(sort).toEqual([{ col: 3, desc: false }]);
  });

  it("names the next action for the tooltip", () => {
    expect(nextSortAction([], 1)).toBe("asc");
    expect(nextSortAction([{ col: 1, desc: false }], 1)).toBe("desc");
    expect(nextSortAction([{ col: 1, desc: true }], 1)).toBe("clear");
  });
});
