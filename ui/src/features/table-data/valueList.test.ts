import { describe, expect, it } from "vitest";
import { parseValueList } from "./valueList";

describe("parseValueList", () => {
  it("splits on commas and trims each value", () => {
    expect(parseValueList("a, b ,c")).toEqual(["a", "b", "c"]);
    expect(parseValueList("  Đức Anh ,  Bình ")).toEqual(["Đức Anh", "Bình"]);
  });

  it("ignores empty items", () => {
    expect(parseValueList("")).toEqual([]);
    expect(parseValueList("  ")).toEqual([]);
    expect(parseValueList("a,, ,b,")).toEqual(["a", "b"]);
  });

  it("keeps commas, spaces and doubled quotes inside double quotes", () => {
    expect(parseValueList('"a,b", c')).toEqual(["a,b", "c"]);
    expect(parseValueList(' " padded " ,x')).toEqual([" padded ", "x"]);
    expect(parseValueList('"say ""hi""", O\'Reilly')).toEqual(['say "hi"', "O'Reilly"]);
    expect(parseValueList('"", a')).toEqual(["", "a"]);
  });

  it("takes quotes inside an unquoted value literally and an unclosed quote to the end", () => {
    expect(parseValueList('5" pipe, b')).toEqual(['5" pipe', "b"]);
    expect(parseValueList('"open, still')).toEqual(["open, still"]);
  });
});
