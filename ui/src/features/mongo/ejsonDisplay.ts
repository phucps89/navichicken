/**
 * Documents as the app shows them: canonical Extended JSON (what the backend
 * sends in `DocRow.ejson` / `DocRow.id`) printed as shell-JSON, exactly as
 * the Rust formatter (`nc-driver-mongo` `shell_json::format`) prints it:
 * constructor forms where mongosh has one (`ObjectId("…")`, `NumberLong("…")`,
 * `ISODate("…Z")`, …), canonical Extended JSON objects otherwise (NaN and
 * infinite doubles, dates outside years 0–9999, symbols, code, undefined, DB
 * pointers, regular expressions a `/…/` literal cannot spell).
 *
 * Documents keep their field order: [`parseEjson`] reads objects as `Map`s
 * (`JSON.parse` would move integer-like keys such as `"10"` to the front).
 * Plain objects are accepted too.
 */

/** A JSON value with objects as insertion-ordered maps. */
export type EjsonValue = null | boolean | number | string | EjsonValue[] | Map<string, EjsonValue>;

// ---------------------------------------------------------------------------
// Order-preserving JSON reader

/** Reads JSON text, objects as `Map`s in field order. Throws `SyntaxError` on invalid JSON. */
export function parseEjson(text: string): EjsonValue {
  let pos = 0;
  const fail = (): never => {
    throw new SyntaxError(`invalid JSON at ${pos}`);
  };
  const blank = () => {
    while (pos < text.length && " \t\n\r".includes(text[pos]!)) pos++;
  };
  const stringToken = (): string => {
    const start = pos;
    pos++;
    while (pos < text.length && text[pos] !== '"') pos += text[pos] === "\\" ? 2 : 1;
    if (pos >= text.length) fail();
    pos++;
    return JSON.parse(text.slice(start, pos)) as string;
  };
  const value = (): EjsonValue => {
    blank();
    const c = text[pos];
    if (c === "{") {
      pos++;
      const map = new Map<string, EjsonValue>();
      blank();
      if (text[pos] === "}") {
        pos++;
        return map;
      }
      for (;;) {
        blank();
        if (text[pos] !== '"') fail();
        const key = stringToken();
        blank();
        if (text[pos] !== ":") fail();
        pos++;
        map.set(key, value());
        blank();
        if (text[pos] === ",") pos++;
        else if (text[pos] === "}") {
          pos++;
          return map;
        } else fail();
      }
    }
    if (c === "[") {
      pos++;
      const items: EjsonValue[] = [];
      blank();
      if (text[pos] === "]") {
        pos++;
        return items;
      }
      for (;;) {
        items.push(value());
        blank();
        if (text[pos] === ",") pos++;
        else if (text[pos] === "]") {
          pos++;
          return items;
        } else fail();
      }
    }
    if (c === '"') return stringToken();
    const m = /^(?:true|false|null|-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?)/.exec(text.slice(pos, pos + 400));
    if (!m) return fail();
    pos += m[0].length;
    return JSON.parse(m[0]) as EjsonValue;
  };
  const result = value();
  blank();
  if (pos !== text.length) fail();
  return result;
}

// ---------------------------------------------------------------------------
// Shapes

/** The fields of an object (`Map` or plain), in order; `null` for anything else. */
export function entriesOf(v: unknown): [string, unknown][] | null {
  if (v instanceof Map) return [...(v as Map<string, unknown>).entries()];
  if (typeof v === "object" && v !== null && !Array.isArray(v)) return Object.entries(v);
  return null;
}

/** A field of an object (`undefined` when absent or not an object). */
export function fieldOf(v: unknown, key: string): unknown {
  if (v instanceof Map) return (v as Map<string, unknown>).get(key);
  if (typeof v === "object" && v !== null && !Array.isArray(v) && Object.hasOwn(v, key)) return (v as Record<string, unknown>)[key];
  return undefined;
}

const isString = (v: unknown): v is string => typeof v === "string";

/** An Extended JSON type wrapper, recognised by its exact shape. */
type Wrapper =
  | { t: "oid"; hex: string }
  | { t: "int32"; text: string }
  | { t: "int64"; text: string }
  | { t: "double"; text: string }
  | { t: "decimal"; text: string }
  | { t: "date"; ms: string; value: number }
  | { t: "binary"; base64: string; subType: number }
  | { t: "uuid"; hex: string }
  | { t: "timestamp"; time: number; increment: number }
  | { t: "regex"; pattern: string; options: string }
  | { t: "code"; code: string; scope: unknown }
  | { t: "symbol"; text: string }
  | { t: "minKey" }
  | { t: "maxKey" }
  | { t: "undefined" }
  | { t: "dbPointer"; ref: string; oid: string };

function exactKeys(entries: [string, unknown][], keys: string[]): boolean {
  return entries.length === keys.length && entries.every(([k], i) => k === keys[i]);
}

function wrapperOf(v: unknown): Wrapper | null {
  const entries = entriesOf(v);
  if (!entries || entries.length === 0 || entries.length > 2) return null;
  const [key, inner] = entries[0]!;
  if (entries.length === 2) {
    if (key === "$code" && entries[1]![0] === "$scope" && isString(inner) && entriesOf(entries[1]![1])) {
      return { t: "code", code: inner, scope: entries[1]![1] };
    }
    return null;
  }
  const sub = entriesOf(inner);
  switch (key) {
    case "$oid":
      return isString(inner) ? { t: "oid", hex: inner } : null;
    case "$numberInt":
      return isString(inner) ? { t: "int32", text: inner } : null;
    case "$numberLong":
      return isString(inner) ? { t: "int64", text: inner } : null;
    case "$numberDouble":
      return isString(inner) ? { t: "double", text: inner } : null;
    case "$numberDecimal":
      return isString(inner) ? { t: "decimal", text: inner } : null;
    case "$symbol":
      return isString(inner) ? { t: "symbol", text: inner } : null;
    case "$code":
      return isString(inner) ? { t: "code", code: inner, scope: undefined } : null;
    case "$uuid":
      return isString(inner) ? { t: "uuid", hex: inner } : null;
    case "$minKey":
      return inner === 1 ? { t: "minKey" } : null;
    case "$maxKey":
      return inner === 1 ? { t: "maxKey" } : null;
    case "$undefined":
      return inner === true ? { t: "undefined" } : null;
    case "$date": {
      if (isString(inner)) {
        // Relaxed form: ISO-8601 text.
        const ms = Date.parse(inner);
        return Number.isNaN(ms) ? null : { t: "date", ms: String(ms), value: ms };
      }
      const long = sub && exactKeys(sub, ["$numberLong"]) ? sub[0]![1] : undefined;
      return isString(long) && /^-?\d+$/.test(long) ? { t: "date", ms: long, value: Number(long) } : null;
    }
    case "$binary": {
      const base64 = fieldOf(inner, "base64");
      const subType = fieldOf(inner, "subType");
      return sub && sub.length === 2 && isString(base64) && isString(subType) && /^[0-9a-fA-F]{1,2}$/.test(subType)
        ? { t: "binary", base64, subType: parseInt(subType, 16) }
        : null;
    }
    case "$timestamp": {
      const time = fieldOf(inner, "t");
      const increment = fieldOf(inner, "i");
      return sub && sub.length === 2 && typeof time === "number" && typeof increment === "number" ? { t: "timestamp", time, increment } : null;
    }
    case "$regularExpression": {
      const pattern = fieldOf(inner, "pattern");
      const options = fieldOf(inner, "options");
      return sub && sub.length === 2 && isString(pattern) && isString(options) ? { t: "regex", pattern, options } : null;
    }
    case "$dbPointer": {
      const ref = fieldOf(inner, "$ref");
      const oid = wrapperOf(fieldOf(inner, "$id"));
      return sub && sub.length === 2 && isString(ref) && oid?.t === "oid" ? { t: "dbPointer", ref, oid: oid.hex } : null;
    }
    default:
      return null;
  }
}

// ---------------------------------------------------------------------------
// Formatter (mirrors shell_json.rs `write_value` and friends)

/** Shell-JSON of a canonical Extended JSON value; `pretty` puts each field and element on its own line (two-space indent). */
export function ejsonToShell(v: unknown, pretty: boolean): string {
  const out: string[] = [];
  writeValue(out, v, pretty ? 0 : null);
  return out.join("");
}

function writeValue(out: string[], v: unknown, indent: number | null): void {
  if (v === null || v === undefined) {
    out.push("null");
    return;
  }
  if (typeof v === "boolean") {
    out.push(String(v));
    return;
  }
  if (typeof v === "string") {
    writeString(out, v);
    return;
  }
  if (typeof v === "number") {
    // Relaxed Extended JSON: an integer is an Int32 when it fits, else a double.
    if (Number.isInteger(v) && v >= -2147483648 && v <= 2147483647 && !Object.is(v, -0)) out.push(String(v));
    else writeDouble(out, String(v));
    return;
  }
  if (Array.isArray(v)) {
    writeArray(out, v, indent);
    return;
  }
  const w = wrapperOf(v);
  if (w) {
    writeWrapper(out, w);
    return;
  }
  writeDocument(out, entriesOf(v) ?? [], indent);
}

function writeWrapper(out: string[], w: Wrapper): void {
  switch (w.t) {
    case "oid":
      out.push(`ObjectId("${w.hex}")`);
      return;
    case "int32":
      out.push(w.text);
      return;
    case "int64":
      out.push(`NumberLong("${w.text}")`);
      return;
    case "double":
      writeDouble(out, w.text);
      return;
    case "decimal":
      out.push(`NumberDecimal("${w.text}")`);
      return;
    case "date": {
      const d = Math.abs(w.value) <= 8.64e15 ? new Date(w.value) : null;
      const year = d?.getUTCFullYear();
      if (d && year !== undefined && year >= 0 && year <= 9999) out.push(`ISODate("${d.toISOString()}")`);
      else out.push(`{$date: {$numberLong: "${w.ms}"}}`);
      return;
    }
    case "binary":
      out.push(`BinData(${w.subType}, "${w.base64}")`);
      return;
    case "uuid":
      out.push(`BinData(4, "${hexToBase64(w.hex.replaceAll("-", ""))}")`);
      return;
    case "timestamp":
      out.push(`Timestamp(${w.time}, ${w.increment})`);
      return;
    case "regex":
      if (regexLiteralReadsBack(w.pattern, w.options)) out.push(`/${w.pattern}/${w.options}`);
      else {
        out.push("{$regularExpression: {pattern: ");
        writeString(out, w.pattern);
        out.push(", options: ");
        writeString(out, w.options);
        out.push("}}");
      }
      return;
    case "code":
      out.push("{$code: ");
      writeString(out, w.code);
      if (w.scope !== undefined) {
        out.push(", $scope: ");
        writeValue(out, w.scope, null);
      }
      out.push("}");
      return;
    case "symbol":
      out.push("{$symbol: ");
      writeString(out, w.text);
      out.push("}");
      return;
    case "minKey":
      out.push("MinKey()");
      return;
    case "maxKey":
      out.push("MaxKey()");
      return;
    case "undefined":
      out.push("{$undefined: true}");
      return;
    case "dbPointer":
      out.push("{$dbPointer: {$ref: ");
      writeString(out, w.ref);
      out.push(`, $id: ObjectId("${w.oid}")}}`);
      return;
  }
}

/**
 * A double as `Number#toString` spells it, with `.0` added to an integral
 * value so it never reads back as an integer (`1.0`, `-0.0`, `1e+300`).
 * NaN and infinities have no literal: canonical `{$numberDouble: "NaN"}`.
 */
function writeDouble(out: string[], text: string): void {
  if (text === "NaN" || text === "Infinity" || text === "-Infinity") {
    out.push(`{$numberDouble: "${text}"}`);
    return;
  }
  const n = Number(text);
  if (Number.isNaN(n)) {
    out.push(`{$numberDouble: "NaN"}`);
    return;
  }
  if (!Number.isFinite(n)) {
    out.push(`{$numberDouble: "${n > 0 ? "Infinity" : "-Infinity"}"}`);
    return;
  }
  if (n === 0) {
    out.push(Object.is(n, -0) ? "-0.0" : "0.0");
    return;
  }
  const s = String(n);
  out.push(s.includes(".") || s.includes("e") ? s : `${s}.0`);
}

function hexToBase64(hex: string): string {
  let bin = "";
  for (let i = 0; i + 1 < hex.length; i += 2) bin += String.fromCharCode(parseInt(hex.slice(i, i + 2), 16));
  return btoa(bin);
}

function writeDocument(out: string[], entries: [string, unknown][], indent: number | null): void {
  if (entries.length === 0) {
    out.push("{}");
    return;
  }
  out.push("{");
  entries.forEach(([k, v], n) => {
    separator(out, n, indent);
    writeKey(out, k);
    out.push(": ");
    writeValue(out, v, indent === null ? null : indent + 1);
  });
  close(out, "}", indent);
}

function writeArray(out: string[], items: unknown[], indent: number | null): void {
  if (items.length === 0) {
    out.push("[]");
    return;
  }
  out.push("[");
  items.forEach((v, n) => {
    separator(out, n, indent);
    writeValue(out, v, indent === null ? null : indent + 1);
  });
  close(out, "]", indent);
}

function separator(out: string[], n: number, indent: number | null): void {
  if (indent === null) {
    if (n > 0) out.push(", ");
    return;
  }
  if (n > 0) out.push(",");
  out.push("\n", "  ".repeat(indent + 1));
}

function close(out: string[], bracket: string, indent: number | null): void {
  if (indent !== null) out.push("\n", "  ".repeat(indent));
  out.push(bracket);
}

const IDENT = /^[A-Za-z_$][A-Za-z0-9_$]*$/;

/** A key is bare when it is an identifier, else a quoted string. */
function writeKey(out: string[], k: string): void {
  if (IDENT.test(k)) out.push(k);
  else writeString(out, k);
}

/** A double-quoted string with JSON escapes (and U+2028 / U+2029 escaped). */
export function shellString(s: string): string {
  const out: string[] = [];
  writeString(out, s);
  return out.join("");
}

function writeString(out: string[], s: string): void {
  let text = '"';
  for (const c of s) {
    switch (c) {
      case '"':
        text += '\\"';
        break;
      case "\\":
        text += "\\\\";
        break;
      case "\n":
        text += "\\n";
        break;
      case "\r":
        text += "\\r";
        break;
      case "\t":
        text += "\\t";
        break;
      case "\b":
        text += "\\b";
        break;
      case "\f":
        text += "\\f";
        break;
      default: {
        const code = c.codePointAt(0)!;
        text += code < 0x20 || code === 0x2028 || code === 0x2029 ? `\\u${code.toString(16).padStart(4, "0")}` : c;
      }
    }
  }
  out.push(`${text}"`);
}

const isLineBreak = (c: string) => c === "\n" || c === "\r" || c === " " || c === " ";

/** Whether `/pattern/options` reads back as this regular expression (shell_json.rs `regex_literal_reads_back`). */
function regexLiteralReadsBack(pattern: string, options: string): boolean {
  if (pattern === "" || pattern.startsWith("*") || !/^[A-Za-z]*$/.test(options)) return false;
  const chars = [...pattern];
  let inClass = false;
  for (let i = 0; i < chars.length; i++) {
    const c = chars[i]!;
    if (c === "\\") {
      const next = chars[++i];
      if (next === undefined || isLineBreak(next) || next === "\0") return false;
    } else if (c === "/" && !inClass) return false;
    else if (c === "[") inClass = true;
    else if (c === "]") inClass = false;
    else if (isLineBreak(c) || c === "\0") return false;
  }
  return !inClass;
}

// ---------------------------------------------------------------------------
// Types

/** The BSON type name of a canonical Extended JSON value (`ObjectId`, `Int64`, `Decimal128`, `Date`, `Binary`, …). */
export function ejsonTypeLabel(v: unknown): string {
  if (v === null || v === undefined) return "Null";
  if (typeof v === "boolean") return "Boolean";
  if (typeof v === "string") return "String";
  if (typeof v === "number") return Number.isInteger(v) ? "Int32" : "Double";
  if (Array.isArray(v)) return "Array";
  const w = wrapperOf(v);
  if (!w) return "Object";
  const labels: Record<Wrapper["t"], string> = {
    oid: "ObjectId",
    int32: "Int32",
    int64: "Int64",
    double: "Double",
    decimal: "Decimal128",
    date: "Date",
    binary: "Binary",
    uuid: "Binary",
    timestamp: "Timestamp",
    regex: "Regex",
    code: "Code",
    symbol: "Symbol",
    minKey: "MinKey",
    maxKey: "MaxKey",
    undefined: "Undefined",
    dbPointer: "DBPointer",
  };
  return labels[w.t];
}

/** A nested value (document or array, not a type wrapper). */
export function isContainer(v: unknown): boolean {
  return Array.isArray(v) || (entriesOf(v) !== null && wrapperOf(v) === null);
}

// ---------------------------------------------------------------------------
// Cell edits

/** The scalar types a grid cell edits in place, keeping the type. */
export type ScalarType = "string" | "int32" | "int64" | "double" | "decimal" | "bool" | "date";

/** The editable scalar type of a canonical value; `null` for anything else (edited in the document editor). */
export function scalarTypeOf(v: unknown): ScalarType | null {
  if (typeof v === "string") return "string";
  if (typeof v === "boolean") return "bool";
  const w = wrapperOf(v);
  switch (w?.t) {
    case "int32":
    case "int64":
    case "double":
    case "decimal":
      return w.t;
    case "date": {
      const year = Math.abs(w.value) <= 8.64e15 ? new Date(w.value).getUTCFullYear() : -1;
      return year >= 0 && year <= 9999 ? "date" : null;
    }
    default:
      return null;
  }
}

/** The text a cell editor starts with: the value without its constructor; `null` when the cell is not edited in place. */
export function editTextOf(v: unknown): string | null {
  const type = scalarTypeOf(v);
  if (type === null) return null;
  if (type === "string") return v as string;
  if (type === "bool") return String(v);
  const w = wrapperOf(v)!;
  switch (w.t) {
    case "int32":
    case "int64":
    case "decimal":
      return w.text;
    case "double":
      return ejsonToShell(v, false).replace(/^\{\$numberDouble: "(.*)"\}$/, "$1");
    case "date":
      return new Date(w.value).toISOString();
    default:
      return null;
  }
}

/** Why typed text is not a value of the field's type. */
export type EditError = Exclude<ScalarType, "string">;

const INT64_MIN = -(2n ** 63n);
const INT64_MAX = 2n ** 63n - 1n;
const DECIMAL = /^[+-]?((\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?|NaN|Inf|Infinity)$/i;
const DOUBLE = /^[+-]?((\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?|Infinity)$|^NaN$/;
const ISO_INSTANT = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d{1,3})?)?(Z|[+-]\d{2}:\d{2})$/;

/**
 * Typed text as a new canonical value of the same type as `original`
 * (`scalarTypeOf`): a string as typed, an Int32 / Int64 in range, a double,
 * a Decimal128, `true` / `false`, a date with its time zone. Never changes
 * the type: text that is not a value of it is an error.
 */
export function parseEditText(original: unknown, text: string): { ok: true; value: unknown } | { ok: false; error: EditError } {
  const type = scalarTypeOf(original);
  const s = text.trim();
  switch (type) {
    case "string":
      return { ok: true, value: text };
    case "bool":
      return s === "true" || s === "false" ? { ok: true, value: s === "true" } : { ok: false, error: "bool" };
    case "int32": {
      if (!/^[+-]?\d+$/.test(s)) return { ok: false, error: "int32" };
      const n = BigInt(s);
      return n >= -2147483648n && n <= 2147483647n ? { ok: true, value: new Map([["$numberInt", n.toString()]]) } : { ok: false, error: "int32" };
    }
    case "int64": {
      if (!/^[+-]?\d+$/.test(s)) return { ok: false, error: "int64" };
      const n = BigInt(s);
      return n >= INT64_MIN && n <= INT64_MAX ? { ok: true, value: new Map([["$numberLong", n.toString()]]) } : { ok: false, error: "int64" };
    }
    case "double": {
      if (!DOUBLE.test(s)) return { ok: false, error: "double" };
      const n = Number(s);
      const canonical = Number.isNaN(n) ? "NaN" : !Number.isFinite(n) ? (n > 0 ? "Infinity" : "-Infinity") : Object.is(n, -0) ? "-0.0" : String(n);
      return { ok: true, value: new Map([["$numberDouble", canonical]]) };
    }
    case "decimal":
      return DECIMAL.test(s) ? { ok: true, value: new Map([["$numberDecimal", s]]) } : { ok: false, error: "decimal" };
    case "date": {
      const ms = ISO_INSTANT.test(s) ? Date.parse(s) : NaN;
      const year = Number.isNaN(ms) ? -1 : new Date(ms).getUTCFullYear();
      return year >= 0 && year <= 9999 ? { ok: true, value: new Map([["$date", new Map([["$numberLong", String(ms)]])]]) } : { ok: false, error: "date" };
    }
    default:
      return { ok: false, error: "bool" };
  }
}

// ---------------------------------------------------------------------------
// Shell text surgery

/**
 * `text` (a document as the Rust formatter writes it, from
 * `mongo_document_text`) with the value of its top-level field `key`
 * replaced by `valueText`; every other character stays as it was. Throws
 * when the text cannot be followed or holds no such field: nothing is
 * guessed.
 */
export function replaceTopLevelValue(text: string, key: string, valueText: string): string {
  let pos = 0;
  const fail = (why: string): never => {
    throw new Error(`cannot read the document text (${why} at ${pos})`);
  };
  const blank = () => {
    while (pos < text.length && /\s/.test(text[pos]!)) pos++;
  };
  const expect = (c: string) => {
    blank();
    if (text[pos] !== c) fail(`expected ${c}`);
    pos++;
  };
  const quoted = (): string => {
    const start = pos;
    pos++;
    while (pos < text.length && text[pos] !== '"') pos += text[pos] === "\\" ? 2 : 1;
    if (pos >= text.length) fail("unterminated string");
    pos++;
    return JSON.parse(text.slice(start, pos)) as string;
  };
  const keyToken = (): string => {
    blank();
    if (text[pos] === '"') return quoted();
    const m = /^[A-Za-z_$][A-Za-z0-9_$]*/.exec(text.slice(pos));
    if (!m) return fail("expected a key");
    pos += m[0].length;
    return m[0];
  };
  const skipValue = (): void => {
    blank();
    const c = text[pos];
    if (c === undefined) return fail("unexpected end");
    if (c === '"') {
      quoted();
    } else if (c === "{") {
      pos++;
      blank();
      if (text[pos] === "}") {
        pos++;
        return;
      }
      for (;;) {
        keyToken();
        expect(":");
        skipValue();
        blank();
        if (text[pos] === ",") pos++;
        else return expect("}");
      }
    } else if (c === "[") {
      pos++;
      blank();
      if (text[pos] === "]") {
        pos++;
        return;
      }
      for (;;) {
        skipValue();
        blank();
        if (text[pos] === ",") pos++;
        else return expect("]");
      }
    } else if (c === "/") {
      // A regular expression literal: up to the slash closing it (outside a class), then its flags.
      pos++;
      let inClass = false;
      for (;;) {
        const ch = text[pos];
        if (ch === undefined || isLineBreak(ch)) return fail("unterminated regular expression");
        pos++;
        if (ch === "\\") pos++;
        else if (ch === "[") inClass = true;
        else if (ch === "]") inClass = false;
        else if (ch === "/" && !inClass) break;
      }
      while (pos < text.length && /[A-Za-z]/.test(text[pos]!)) pos++;
    } else if (/[A-Za-z_$]/.test(c)) {
      // A word (`true`, `null`, `MinKey`) or a constructor call (`ObjectId("…")`).
      keyToken();
      blank();
      if (text[pos] === "(") {
        pos++;
        blank();
        if (text[pos] === ")") {
          pos++;
          return;
        }
        for (;;) {
          skipValue();
          blank();
          if (text[pos] === ",") pos++;
          else return expect(")");
        }
      }
    } else {
      const m = /^[-+0-9.eE]+/.exec(text.slice(pos));
      if (!m) return fail("unexpected character");
      pos += m[0].length;
    }
  };

  expect("{");
  blank();
  let found: [number, number] | null = null;
  if (text[pos] === "}") pos++;
  else {
    for (;;) {
      const k = keyToken();
      expect(":");
      blank();
      const start = pos;
      skipValue();
      if (k === key) {
        if (found) fail("duplicate key");
        found = [start, pos];
      }
      blank();
      if (text[pos] === ",") pos++;
      else {
        expect("}");
        break;
      }
    }
  }
  blank();
  if (pos !== text.length) fail("text after the document");
  if (!found) return fail(`no field ${key}`);
  return text.slice(0, found[0]) + valueText + text.slice(found[1]);
}
