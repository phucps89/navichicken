import { describe, expect, it } from "vitest";
import { formatDuration, formatNumber } from "./format";

describe("format", () => {
  it("formats numbers by language", () => {
    expect(formatNumber(1240, "en")).toBe("1,240");
    expect(formatNumber(1240, "vi")).toBe("1.240");
    expect(formatNumber(1234567.5, "vi")).toBe("1.234.567,5");
  });

  it("formats durations from milliseconds", () => {
    expect(formatDuration(38, "en")).toBe("38 ms");
    expect(formatDuration(38.6, "en")).toBe("39 ms");
    expect(formatDuration(1240, "en")).toBe("1.24 sec");
    expect(formatDuration(1240, "vi")).toBe("1,24 giây");
    expect(formatDuration(125_000, "en")).toBe("2 min 5 sec");
    expect(formatDuration(3_725_000, "vi")).toBe("1 giờ 2 phút 5 giây");
    expect(formatDuration(60_000, "en")).toBe("1 min");
  });
});
