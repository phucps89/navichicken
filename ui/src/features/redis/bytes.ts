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
    return { t: "base64", v: toBase64(bytes) };
  }
}

function toBase64(bytes: Uint8Array): string {
  let s = "";
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(s);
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
 * Characters that would hide or fake what a text holds: control (`Cc`:
 * NUL, `\n`, ESC...) and format characters (`Cf`: bidi controls such as
 * U+202E, zero-width characters), and the line / paragraph separators.
 */
const HIDDEN = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u;

/**
 * Whether a text must be shown (and edited) escaped: it holds a character
 * from [`HIDDEN`], or starts with `"` (it would read as an escaped name).
 */
export function needsEscape(text: string): boolean {
  return text.startsWith('"') || HIDDEN.test(text);
}

/**
 * A text in escaped form, without the quotes: `\\`, `\"`, `\n` `\r` `\t`
 * `\a` `\b`, every other hidden character as the `\xhh` of its UTF-8
 * bytes; printable characters (non-ASCII included) as they are.
 * [`displayToBytes`] in `escaped` mode reads it back to the same text.
 */
export function escapeText(text: string): string {
  let out = "";
  for (const ch of text) {
    const code = ch.codePointAt(0)!;
    const named = code < 0x80 ? NAMED[code] : undefined;
    if (named) out += named;
    else if (HIDDEN.test(ch)) for (const byte of utf8.encode(ch)) out += `\\x${byte.toString(16).padStart(2, "0")}`;
    else out += ch;
  }
  return out;
}

/** How a text (a whole key, or a segment of one) is shown: as is, or escaped in quotes when [`needsEscape`]. */
export function displayText(text: string): string {
  return needsEscape(text) ? `"${escapeText(text)}"` : text;
}

/**
 * How a key (or value) is shown. UTF-8 text is shown as is, unless it
 * holds control or format characters or starts with `"`: then it is
 * escaped in quotes ([`displayText`]). Other bytes are shown as redis-cli
 * shows them, escaped and in quotes (`"\xff\x00k"`). So text shown
 * without quotes is exactly its characters, two different keys never look
 * the same, and a quoted display reads back to the same bytes with
 * [`displayToBytes`] in `escaped` mode.
 */
export function bytesToDisplay(b: IpcBytes): string {
  return b.t === "utf8" ? displayText(b.v) : `"${escapeBytes(b)}"`;
}

/**
 * How an existing name is put in a field to edit: plain text in `text`
 * mode; text that needs escapes, or bytes that are not UTF-8, in `escaped`
 * mode, so editing never drops a byte (an `<input>` strips newlines).
 */
export function toEditable(b: IpcBytes): { mode: BytesMode; text: string } {
  if (b.t === "utf8") return needsEscape(b.v) ? { mode: "escaped", text: escapeText(b.v) } : { mode: "text", text: b.v };
  return { mode: "escaped", text: escapeBytes(b) };
}

/**
 * How an existing value is put in a multi-line editor (`<textarea>`,
 * CodeMirror) to edit: plain text in `text` mode when it is UTF-8 whose
 * only hidden characters are `\n` and `\t` (both editors keep them);
 * anything else in `escaped` mode, so editing never drops or changes a
 * byte: a `\r` (editors turn `\r\n` into `\n`), any other hidden
 * character, or bytes that are not UTF-8. A leading `"` stays text here:
 * an editor shows the value itself, never a display name.
 */
export function toEditableMultiline(b: IpcBytes): { mode: BytesMode; text: string } {
  if (b.t === "utf8") return HIDDEN_IN_LINES.test(b.v) ? { mode: "escaped", text: escapeText(b.v) } : { mode: "text", text: b.v };
  return { mode: "escaped", text: escapeBytes(b) };
}

/** [`HIDDEN`] characters except `\n` and `\t`, which multi-line editors keep. */
const HIDDEN_IN_LINES = /(?![\n\t])[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u;

/** Characters [`escapeText`] writes for one character. */
function escapedCharLength(ch: string): number {
  const code = ch.codePointAt(0)!;
  if (code < 0x80 && NAMED[code]) return 2;
  if (HIDDEN.test(ch)) return 4 * utf8.encode(ch).length;
  return ch.length;
}

/** The first `n` bytes of base64 text `v` (all of them when shorter). */
function base64Head(v: string, n: number): Uint8Array {
  return toByteArray({ t: "base64", v: v.slice(0, Math.ceil(n / 3) * 4) }).subarray(0, n);
}

/** Bytes in base64 text `v` (without decoding it). */
function base64Length(v: string): number {
  return (v.length / 4) * 3 - (v.endsWith("==") ? 2 : v.endsWith("=") ? 1 : 0);
}

/**
 * The length of the text [`toEditable`] (or, `multiline`,
 * [`toEditableMultiline`]) gives for `b`, counted without building it and
 * only as far as needed: any text longer than `limit` gives a number
 * above `limit`. Escaped text counts its escapes (`\xff` is 4 characters).
 */
export function editableLength(b: IpcBytes, multiline: boolean, limit: number): number {
  let n = 0;
  if (b.t === "utf8") {
    if (!(multiline ? HIDDEN_IN_LINES.test(b.v) : needsEscape(b.v))) return b.v.length;
    for (const ch of b.v) {
      n += escapedCharLength(ch);
      if (n > limit) break;
    }
    return n;
  }
  // Every byte takes at least one character: the first limit + 1 bytes settle it.
  for (const byte of base64Head(b.v, limit + 1)) {
    n += NAMED[byte] ? 2 : byte >= 0x20 && byte <= 0x7e ? 1 : 4;
    if (n > limit) break;
  }
  return n;
}

/**
 * The first `n` characters (UTF-8 text; a surrogate pair is never split)
 * or bytes of `b`, and whether that is less than all of it. Bytes that are
 * not UTF-8 stay base64, so the head is shown and edited escaped like the
 * whole value.
 */
function headOf(b: IpcBytes, n: number): { head: IpcBytes; cut: boolean } {
  if (b.t === "utf8") {
    if (b.v.length <= n) return { head: b, cut: false };
    const high = b.v.charCodeAt(n - 1);
    const end = high >= 0xd800 && high <= 0xdbff ? n - 1 : n;
    return { head: { t: "utf8", v: b.v.slice(0, end) }, cut: true };
  }
  return { head: { t: "base64", v: toBase64(base64Head(b.v, n)) }, cut: base64Length(b.v) > n };
}

/**
 * [`toEditableMultiline`] of the head of `b` ([`headOf`]), in the mode the
 * whole value takes: a hidden character after the head still makes it
 * escaped.
 */
export function editableHead(b: IpcBytes, n: number): { mode: BytesMode; text: string } {
  const { head } = headOf(b, n);
  if (b.t === "utf8" && head.t === "utf8") return HIDDEN_IN_LINES.test(b.v) ? { mode: "escaped", text: escapeText(head.v) } : { mode: "text", text: head.v };
  return { mode: "escaped", text: escapeBytes(head) };
}

/**
 * [`bytesToDisplay`] of the head of `b` ([`headOf`]), quoted when the whole
 * value would be; `cut` when the head is not all of it.
 */
export function displayHead(b: IpcBytes, n: number): { text: string; cut: boolean } {
  const { head, cut } = headOf(b, n);
  if (b.t === "utf8" && head.t === "utf8") return { text: needsEscape(b.v) ? `"${escapeText(head.v)}"` : head.v, cut };
  return { text: `"${escapeBytes(head)}"`, cut };
}

/** The bytes in escaped form (no quotes), whether they are text or not. */
export function toEscaped(b: IpcBytes): string {
  return b.t === "utf8" ? escapeText(b.v) : escapeBytes(b);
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
