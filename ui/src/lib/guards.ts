// Runtime checks for stored JSON read back as a typed value.

export type Guard = (v: unknown) => boolean;

export const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
export const str: Guard = (v) => typeof v === "string";
export const num: Guard = (v) => typeof v === "number";
export const bool: Guard = (v) => typeof v === "boolean";
export const nullable =
  (g: Guard): Guard =>
  (v) =>
    v === null || g(v);
export const list =
  (g: Guard): Guard =>
  (v) =>
    Array.isArray(v) && v.every(g);
export const oneOf =
  (...values: string[]): Guard =>
  (v) =>
    typeof v === "string" && values.includes(v);
/** An object with every field of `T` passing its guard (the compiler requires them all); extra fields are allowed. */
export const shape =
  <T>(fields: Record<keyof T, Guard>): Guard =>
  (v) =>
    isRecord(v) && Object.entries<Guard>(fields).every(([key, g]) => g(v[key]));

/** `text` as JSON; `undefined` when it is not. */
export function parseJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}
