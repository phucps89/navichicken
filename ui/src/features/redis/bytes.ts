import type { IpcBytes } from "@/ipc/bindings";

/**
 * How typed text becomes bytes:
 * - `text`: the text as is, in UTF-8 (backslashes and quotes are plain characters);
 * - `escaped`: redis-cli string escapes (see [`displayToBytes`]).
 */
export type BytesMode = "text" | "escaped";

/** Why an escaped text cannot be read. */
export type EscapeErrorReason = "bad_escape" | "trailing_backslash" | "bad_hex" | "bare_quote" | "unclosed_quote";

/** An escaped text that cannot be read; `position` is 1-based, in characters. */
export class EscapeError extends Error {
  readonly reason: EscapeErrorReason;
  readonly position: number;

  constructor(reason: EscapeErrorReason, position: number) {
    super(`${reason} at ${position}`);
    this.name = "EscapeError";
    this.reason = reason;
    this.position = position;
  }
}

const strictUtf8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
const utf8 = new TextEncoder();

/** The bytes `b` stands for. */
export function toByteArray(b: IpcBytes): Uint8Array {
  if (b.t === "utf8") return utf8.encode(b.v);
  const s = atob(b.v);
  const out = new Uint8Array(s.length);
  for (let i = 0; i < s.length; i++) out[i] = s.charCodeAt(i);
  return out;
}

/** `bytes` as the backend sends them: text when valid UTF-8, base64 otherwise. */
export function fromByteArray(bytes: Uint8Array): IpcBytes {
  try {
    return { t: "utf8", v: strictUtf8.decode(bytes) };
  } catch {
    let s = "";
    for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
    return { t: "base64", v: btoa(s) };
  }
}

const NAMED: Record<number, string> = { 0x5c: "\\\\", 0x22: '\\"', 0x0a: "\\n", 0x0d: "\\r", 0x09: "\\t", 0x07: "\\a", 0x08: "\\b" };

/**
 * The bytes as redis-cli writes them inside quotes, without the quotes:
 * printable ASCII as is, `\\`, `\"`, `\n`, `\r`, `\t`, `\a`, `\b`, and
 * `\xhh` for every other byte. [`displayToBytes`] in `escaped` mode reads
 * it back to the same bytes.
 */
export function escapeBytes(b: IpcBytes): string {
  let out = "";
  for (const byte of toByteArray(b)) {
    const named = NAMED[byte];
    if (named) out += named;
    else if (byte >= 0x20 && byte <= 0x7e) out += String.fromCharCode(byte);
    else out += `\\x${byte.toString(16).padStart(2, "0")}`;
  }
  return out;
}

/**
 * How a key (or value) is shown: UTF-8 text as is; other bytes as redis-cli
 * shows them, escaped and in double quotes (`"\xff\x00k"`). The quotes tell
 * the two apart: the UTF-8 text `\xff` is shown without them.
 */
export function bytesToDisplay(b: IpcBytes): string {
  return b.t === "utf8" ? b.v : `"${escapeBytes(b)}"`;
}

const ESCAPES: Record<string, number> = { "\\": 0x5c, '"': 0x22, n: 0x0a, r: 0x0d, t: 0x09, a: 0x07, b: 0x08 };
const HEX = /^[0-9a-fA-F]{2}$/;

/**
 * The bytes of typed text. `text` mode takes it as is (UTF-8). `escaped`
 * mode reads redis-cli escapes and throws [`EscapeError`] rather than guess:
 * - `\xhh` (exactly two hex digits) is one byte; `\\` a backslash, `\"` a
 *   quote, `\n` `\r` `\t` `\a` `\b` their control bytes; any other
 *   backslash sequence, or a backslash at the end, is an error;
 * - a quote must be written `\"`, except one pair around the whole text
 *   (`"\xff"` as the tree shows it), which is left out;
 * - any other character is its UTF-8 bytes.
 * The result is canonical (text when valid UTF-8, base64 otherwise).
 */
export function displayToBytes(text: string, mode: BytesMode): IpcBytes {
  if (mode === "text") return { t: "utf8", v: text };
  const chars = Array.from(text);
  const out: number[] = [];
  let run = "";
  const flush = () => {
    if (run) for (const byte of utf8.encode(run)) out.push(byte);
    run = "";
  };
  const quoted = chars[0] === '"';
  let closed = false;
  for (let i = quoted ? 1 : 0; i < chars.length; i++) {
    const ch = chars[i];
    if (ch === '"') {
      if (quoted && i === chars.length - 1) {
        closed = true;
        break;
      }
      throw new EscapeError("bare_quote", i + 1);
    }
    if (ch !== "\\") {
      run += ch;
      continue;
    }
    flush();
    const next = chars[i + 1];
    if (next === undefined) throw new EscapeError("trailing_backslash", i + 1);
    if (next === "x") {
      const hex = (chars[i + 2] ?? "") + (chars[i + 3] ?? "");
      if (!HEX.test(hex)) throw new EscapeError("bad_hex", i + 1);
      out.push(parseInt(hex, 16));
      i += 3;
    } else {
      const byte = Object.hasOwn(ESCAPES, next) ? ESCAPES[next] : undefined;
      if (byte === undefined) throw new EscapeError("bad_escape", i + 1);
      out.push(byte);
      i += 1;
    }
  }
  if (quoted && !closed) throw new EscapeError("unclosed_quote", 1);
  flush();
  return fromByteArray(Uint8Array.from(out));
}

/** Whether `a` and `b` are the same bytes, whatever their spelling. */
export function sameBytes(a: IpcBytes, b: IpcBytes): boolean {
  if (a.t === b.t && a.v === b.v) return true;
  // Different texts are different bytes; anything else is compared decoded.
  if (a.t === "utf8" && b.t === "utf8") return false;
  return bytesId(a) === bytesId(b);
}

/** A string that is equal for the same bytes and different otherwise (for maps, sets and React keys). */
export function bytesId(b: IpcBytes): string {
  const canonical = b.t === "base64" ? fromByteArray(toByteArray(b)) : b;
  return `${canonical.t === "utf8" ? "u" : "b"}:${canonical.v}`;
}

/** [`displayToBytes`] without throwing: the bytes, or why the text cannot be read. */
export function readBytes(text: string, mode: BytesMode): { bytes: IpcBytes; error: null } | { bytes: null; error: EscapeError } {
  try {
    return { bytes: displayToBytes(text, mode), error: null };
  } catch (e) {
    if (e instanceof EscapeError) return { bytes: null, error: e };
    throw e;
  }
}
