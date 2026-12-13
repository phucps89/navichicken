/**
 * Date and time columns: which column types get the date/time picker, and
 * the text the picker writes (what is sent as the cell's / filter's text).
 * Values are never converted between time zones: the picker shows and edits
 * what the server returned.
 */

/** How a column's values are written. */
export type TemporalKind = "date" | "datetime" | "timestamptz" | "time" | "timetz" | "year";

/**
 * The temporal kind of a column type as the drivers report it, or `null`:
 * MySQL `DATE`, `DATETIME`, `TIMESTAMP`, `TIME`, `YEAR`; Postgres `date`,
 * `timestamp`, `timestamptz`, `time`, `timetz` (also their long spellings
 * and precisions). `interval` is not a point in time: plain text.
 */
export function temporalKind(dbType: string): TemporalKind | null {
  const t = dbType
    .toLowerCase()
    .replace(/\(\d+\)/g, "")
    .replace(/\s+/g, " ")
    .trim();
  switch (t) {
    case "date":
      return "date";
    case "datetime":
    case "timestamp":
    case "timestamp without time zone":
      return "datetime";
    case "timestamptz":
    case "timestamp with time zone":
      return "timestamptz";
    case "time":
    case "time without time zone":
      return "time";
    case "timetz":
    case "time with time zone":
      return "timetz";
    case "year":
      return "year";
    default:
      return null;
  }
}

export const hasDate = (k: TemporalKind) => k === "date" || k === "datetime" || k === "timestamptz";
export const hasTime = (k: TemporalKind) => k === "datetime" || k === "timestamptz" || k === "time" || k === "timetz";
export const hasOffset = (k: TemporalKind) => k === "timestamptz" || k === "timetz";

/** A value split into the parts the picker edits. */
export interface TemporalParts {
  year: number;
  /** 1–12. */
  month: number;
  day: number;
  hour: number;
  minute: number;
  second: number;
  /** Fractional seconds as written (digits only, e.g. `"123456"`), or `""`. */
  fraction: string;
  /** `+07:00` style, or `null` when the value had none. */
  offset: string | null;
}

const RE =
  /^\s*(?:(\d{4})(?:-(\d{1,2})-(\d{1,2}))?)?(?:[T ]?(\d{1,2}):(\d{2})(?::(\d{2})(?:\.(\d+))?)?)?\s*(Z|[+-]\d{2}(?::?\d{2})?)?\s*$/i;

/** `+07`, `+0700`, `Z` → `+07:00` / `+00:00`. */
export function normalizeOffset(raw: string): string {
  if (raw.toUpperCase() === "Z") return "+00:00";
  const m = /^([+-])(\d{2}):?(\d{2})?$/.exec(raw);
  return m ? `${m[1]}${m[2]}:${m[3] ?? "00"}` : raw;
}

/** The parts of `text` (any of the forms the server or the user writes), or `null`. */
export function parseTemporal(text: string, kind: TemporalKind): TemporalParts | null {
  const m = RE.exec(text);
  if (!m || text.trim() === "") return null;
  const [, y, mo, d, h, mi, s, frac, off] = m;
  if (kind === "year") {
    return y && !mo && !h ? { ...EMPTY, year: Number(y) } : null;
  }
  if (hasDate(kind) && !(y && mo && d)) return null;
  if (!hasDate(kind) && y) return null;
  if (kind !== "date" && hasTime(kind) && !h && !hasDate(kind)) return null;
  return {
    year: y ? Number(y) : EMPTY.year,
    month: mo ? Number(mo) : EMPTY.month,
    day: d ? Number(d) : EMPTY.day,
    hour: h ? Number(h) : 0,
    minute: mi ? Number(mi) : 0,
    second: s ? Number(s) : 0,
    fraction: frac ?? "",
    offset: off ? normalizeOffset(off) : null,
  };
}

const EMPTY: TemporalParts = { year: 1970, month: 1, day: 1, hour: 0, minute: 0, second: 0, fraction: "", offset: null };

const pad = (n: number, width = 2) => String(n).padStart(width, "0");

/** The local time zone's offset at `at`, as `+07:00`. */
export function localOffset(at: Date = new Date()): string {
  const minutes = -at.getTimezoneOffset();
  const sign = minutes < 0 ? "-" : "+";
  const abs = Math.abs(minutes);
  return `${sign}${pad(Math.floor(abs / 60))}:${pad(abs % 60)}`;
}

/**
 * The text for `parts`: `YYYY-MM-DD`, `YYYY-MM-DD HH:MM:SS[.f]`,
 * `HH:MM:SS[.f]`, `YYYY`; with-time-zone kinds end with an explicit offset
 * (the value's own, else `fallbackOffset`).
 */
export function formatTemporal(parts: TemporalParts, kind: TemporalKind, fallbackOffset: string = localOffset()): string {
  const date = `${pad(parts.year, 4)}-${pad(parts.month)}-${pad(parts.day)}`;
  const time = `${pad(parts.hour)}:${pad(parts.minute)}:${pad(parts.second)}${parts.fraction ? `.${parts.fraction}` : ""}`;
  const offset = parts.offset ?? fallbackOffset;
  switch (kind) {
    case "year":
      return pad(parts.year, 4);
    case "date":
      return date;
    case "datetime":
      return `${date} ${time}`;
    case "timestamptz":
      return `${date} ${time}${offset}`;
    case "time":
      return time;
    case "timetz":
      return `${time}${offset}`;
  }
}

/** Now (or today at midnight) as parts, keeping `like`'s offset and fraction width. */
export function nowParts(like: TemporalParts | null, dateOnly: boolean, now: Date = new Date()): TemporalParts {
  const width = like?.fraction.length ?? 0;
  const ms = pad(now.getMilliseconds(), 3);
  return {
    year: now.getFullYear(),
    month: now.getMonth() + 1,
    day: now.getDate(),
    hour: dateOnly ? 0 : now.getHours(),
    minute: dateOnly ? 0 : now.getMinutes(),
    second: dateOnly ? 0 : now.getSeconds(),
    fraction: dateOnly ? "0".repeat(width) : (ms + "000").slice(0, width).padEnd(width, "0"),
    offset: like?.offset ?? null,
  };
}
