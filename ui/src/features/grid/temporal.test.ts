import { describe, expect, it } from "vitest";
import { formatTemporal, localOffset, normalizeOffset, nowParts, parseTemporal, temporalKind } from "./temporal";

describe("temporalKind", () => {
  it("knows the MySQL types (result and catalog spellings)", () => {
    expect(temporalKind("DATE")).toBe("date");
    expect(temporalKind("DATETIME")).toBe("datetime");
    expect(temporalKind("datetime(6)")).toBe("datetime");
    expect(temporalKind("TIMESTAMP")).toBe("datetime");
    expect(temporalKind("TIME")).toBe("time");
    expect(temporalKind("time(3)")).toBe("time");
    expect(temporalKind("YEAR")).toBe("year");
  });

  it("knows the Postgres types; interval and others stay text", () => {
    expect(temporalKind("date")).toBe("date");
    expect(temporalKind("timestamp")).toBe("datetime");
    expect(temporalKind("timestamp(3) without time zone")).toBe("datetime");
    expect(temporalKind("timestamptz")).toBe("timestamptz");
    expect(temporalKind("timestamp with time zone")).toBe("timestamptz");
    expect(temporalKind("time")).toBe("time");
    expect(temporalKind("timetz")).toBe("timetz");
    expect(temporalKind("time with time zone")).toBe("timetz");
    for (const other of ["interval", "VARCHAR", "int4", "text", "tsrange", "DATETIMEOFFSET"]) {
      expect(temporalKind(other), other).toBeNull();
    }
  });
});

describe("parse and format", () => {
  it("reads what the server sends and writes each type's format", () => {
    const dt = parseTemporal("2024-02-29T13:14:15.123456", "datetime")!;
    expect(formatTemporal(dt, "datetime")).toBe("2024-02-29 13:14:15.123456");
    expect(formatTemporal(parseTemporal("2026-11-28T02:16:50", "datetime")!, "datetime")).toBe("2026-11-28 02:16:50");
    expect(formatTemporal(parseTemporal("2026-11-28T02:16:50.5+07:00", "datetime")!, "datetime")).toBe("2026-11-28 02:16:50.5");
    expect(formatTemporal(parseTemporal("2026-11-28T02:16:50Z", "date")!, "date")).toBe("2026-11-28");
    const plain = parseTemporal("2024-02-29 13:14:15", "datetime")!;
    expect(formatTemporal(plain, "datetime")).toBe("2024-02-29 13:14:15");
    expect(formatTemporal(parseTemporal("2024-02-29", "date")!, "date")).toBe("2024-02-29");
    expect(formatTemporal(parseTemporal("07:08:09.5", "time")!, "time")).toBe("07:08:09.5");
    expect(formatTemporal(parseTemporal("2024", "year")!, "year")).toBe("2024");
  });

  it("keeps an explicit offset for with-time-zone types, never converting", () => {
    const ts = parseTemporal("2024-01-02T03:04:05.250+05:30", "timestamptz")!;
    expect(formatTemporal(ts, "timestamptz", "+07:00")).toBe("2024-01-02 03:04:05.250+05:30");
    expect(formatTemporal(parseTemporal("2024-01-02T03:04:05Z", "timestamptz")!, "timestamptz")).toBe(
      "2024-01-02 03:04:05+00:00",
    );
    expect(formatTemporal(parseTemporal("13:00:00+07", "timetz")!, "timetz")).toBe("13:00:00+07:00");
    // No offset in the value: the fallback (the original's, else the local one).
    const naive = parseTemporal("2024-01-02 03:04:05", "timestamptz")!;
    expect(formatTemporal(naive, "timestamptz", "-03:00")).toBe("2024-01-02 03:04:05-03:00");
    expect(formatTemporal(naive, "timestamptz")).toBe(`2024-01-02 03:04:05${localOffset()}`);
    expect(normalizeOffset("+0700")).toBe("+07:00");
  });

  it("refuses text that is not of the type", () => {
    expect(parseTemporal("", "date")).toBeNull();
    expect(parseTemporal("13:00:00", "date")).toBeNull();
    expect(parseTemporal("2024-01-02", "time")).toBeNull();
    expect(parseTemporal("hôm qua", "datetime")).toBeNull();
    expect(parseTemporal("2024-01-02", "year")).toBeNull();
  });

  it("now keeps the fraction width and offset of the value", () => {
    const at = new Date(2026, 11, 13, 9, 8, 7, 654);
    const like = parseTemporal("2024-01-02 03:04:05.000000+05:30", "timestamptz");
    expect(formatTemporal(nowParts(like, false, at), "timestamptz")).toBe("2026-12-13 09:08:07.654000+05:30");
    expect(formatTemporal(nowParts(null, true, at), "date")).toBe("2026-12-13");
    expect(formatTemporal(nowParts(null, false, at), "time")).toBe("09:08:07");
  });
});
