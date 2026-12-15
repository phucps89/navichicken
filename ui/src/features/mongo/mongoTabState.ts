import type { DocTarget } from "@/ipc/bindings";

/**
 * What a MongoDB tab is asking: its collection, the find texts (filter,
 * projection, sort, skip, limit) and the aggregate pipeline, all as typed
 * (shell-JSON texts). Collection tabs use the find part (their query bar);
 * query tabs use either, by `mode`. Autosaved as the tab's `content`.
 */
export interface MongoTabState {
  mode: "find" | "aggregate";
  target: DocTarget;
  filter: string;
  projection: string;
  sort: string;
  skip: number;
  /** `null`: no limit (collection tabs page anyway). */
  limit: number | null;
  pipeline: string;
}

/** A new tab's state on `target`: find mode, nothing typed (an empty text is "none"). */
export function defaultTabState(target: DocTarget): MongoTabState {
  return { mode: "find", target, filter: "", projection: "", sort: "", skip: 0, limit: null, pipeline: "[]" };
}

/** The stored form of a tab's state (JSON). */
export function serializeTabState(s: MongoTabState): string {
  return JSON.stringify({
    mode: s.mode,
    target: { database: s.target.database, collection: s.target.collection },
    filter: s.filter,
    projection: s.projection,
    sort: s.sort,
    skip: s.skip,
    limit: s.limit,
    pipeline: s.pipeline,
  });
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

const isCount = (v: unknown): v is number => typeof v === "number" && Number.isSafeInteger(v) && v >= 0;
const str = (v: unknown, fallback: string) => (typeof v === "string" ? v : fallback);

/**
 * A stored state read back. Never throws: text that is not JSON, or not an
 * object, gives the defaults on `fallback`; a field missing or of the wrong
 * type gets its default, the others are kept.
 */
export function parseTabState(text: string, fallback: DocTarget): MongoTabState {
  const defaults = defaultTabState(fallback);
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    return defaults;
  }
  if (!isRecord(raw)) return defaults;
  const t = raw.target;
  const target =
    isRecord(t) && typeof t.database === "string" && typeof t.collection === "string"
      ? { database: t.database, collection: t.collection }
      : defaults.target;
  return {
    mode: raw.mode === "aggregate" || raw.mode === "find" ? raw.mode : defaults.mode,
    target,
    filter: str(raw.filter, defaults.filter),
    projection: str(raw.projection, defaults.projection),
    sort: str(raw.sort, defaults.sort),
    skip: isCount(raw.skip) ? raw.skip : defaults.skip,
    limit: isCount(raw.limit) ? raw.limit : defaults.limit,
    pipeline: str(raw.pipeline, defaults.pipeline),
  };
}
