import { describe, expect, it } from "vitest";
import type { IpcBytes } from "@/ipc/bindings";
import { bytesId, bytesToDisplay, displayToBytes, EscapeError, escapeBytes, fromByteArray, sameBytes, toByteArray, toEditable, toEditableMultiline, toEscaped, editableLength, editableHead, displayHead } from "./bytes";

const b64 = (bytes: number[]): IpcBytes => ({ t: "base64", v: btoa(String.fromCharCode(...bytes)) });
const raw = (b: IpcBytes) => Array.from(toByteArray(b));

/** The reason and 1-based position `displayToBytes(text, "escaped")` refuses `text` with. */
function refusal(text: string) {
  try {
    displayToBytes(text, "escaped");
  } catch (e) {
    if (e instanceof EscapeError) return { reason: e.reason, position: e.position };
    throw e;
  }
  return null;
}

describe("bytes", () => {
  it("bytes_roundtrip_escaped_and_text", () => {
    // Text mode takes the text as is: backslashes and quotes are plain characters.
    expect(displayToBytes("user:1", "text")).toEqual({ t: "utf8", v: "user:1" });
    expect(displayToBytes("a\\xff\"b", "text")).toEqual({ t: "utf8", v: "a\\xff\"b" });
    expect(displayToBytes("", "text")).toEqual({ t: "utf8", v: "" });

    // Escaped mode: every byte value survives escapeBytes → displayToBytes.
    const samples: number[][] = [
      [],
      [0xff, 0xfe, 0x3a, 0x00, 0x6b],
      Array.from({ length: 256 }, (_, i) => i),
      [0x5c, 0x78, 0x66, 0x66], // the 4 characters \xff
      [0x22, 0x5c, 0x22], // "\"
      [0xc3, 0xa9], // é in UTF-8
    ];
    for (const bytes of samples) {
      const b = fromByteArray(Uint8Array.from(bytes));
      expect(raw(displayToBytes(escapeBytes(b), "escaped"))).toEqual(bytes);
      // What the tree shows for a non-UTF-8 key reads back as the same bytes too.
      expect(raw(displayToBytes(`"${escapeBytes(b)}"`, "escaped"))).toEqual(bytes);
    }

    // Results are canonical: valid UTF-8 comes back as text, anything else as base64.
    expect(displayToBytes("caf\\xc3\\xa9", "escaped")).toEqual({ t: "utf8", v: "café" });
    expect(displayToBytes("\\xff\\x00k", "escaped")).toEqual(b64([0xff, 0x00, 0x6b]));
    expect(displayToBytes("é", "escaped")).toEqual({ t: "utf8", v: "é" });
  });

  it("shows UTF-8 as is and other bytes as redis-cli escapes in quotes", () => {
    expect(bytesToDisplay({ t: "utf8", v: "user:1" })).toBe("user:1");
    expect(bytesToDisplay({ t: "utf8", v: "\\xff" })).toBe("\\xff");
    expect(bytesToDisplay(b64([0xff, 0x00, 0x6b]))).toBe('"\\xff\\x00k"');
    expect(bytesToDisplay(b64([0xff, 0x5c, 0x22, 0x0a, 0x0d, 0x09, 0x07, 0x08, 0x7f, 0x20]))).toBe('"\\xff\\\\\\"\\n\\r\\t\\a\\b\\x7f "');
    expect(escapeBytes({ t: "utf8", v: 'a\\b"é' })).toBe('a\\\\b\\"\\xc3\\xa9');
  });

  it("writes a backslash as \\\\ and refuses malformed escapes instead of guessing", () => {
    expect(raw(displayToBytes("a\\\\b", "escaped"))).toEqual([0x61, 0x5c, 0x62]);
    expect(raw(displayToBytes("\\\\xff", "escaped"))).toEqual([0x5c, 0x78, 0x66, 0x66]);
    expect(raw(displayToBytes('\\"', "escaped"))).toEqual([0x22]);
    expect(raw(displayToBytes("\\n\\r\\t\\a\\b", "escaped"))).toEqual([0x0a, 0x0d, 0x09, 0x07, 0x08]);
    expect(raw(displayToBytes("\\xAb", "escaped"))).toEqual([0xab]);

    expect(refusal("a\\q")).toEqual({ reason: "bad_escape", position: 2 });
    expect(refusal("C:\\dir")).toEqual({ reason: "bad_escape", position: 3 });
    expect(refusal("ab\\")).toEqual({ reason: "trailing_backslash", position: 3 });
    expect(refusal("\\x4")).toEqual({ reason: "bad_hex", position: 1 });
    expect(refusal("\\xzz")).toEqual({ reason: "bad_hex", position: 1 });
    expect(refusal('a"b')).toEqual({ reason: "bare_quote", position: 2 });
    expect(refusal('"ab"c"')).toEqual({ reason: "bare_quote", position: 4 });
    expect(refusal('"ab')).toEqual({ reason: "unclosed_quote", position: 1 });
    expect(refusal('"ab\\"')).toEqual({ reason: "unclosed_quote", position: 1 });
    expect(refusal('"')).toEqual({ reason: "unclosed_quote", position: 1 });
    // Text mode never refuses.
    expect(displayToBytes("a\\q\"", "text")).toEqual({ t: "utf8", v: 'a\\q"' });
  });

  it("compares and identifies keys by their bytes", () => {
    expect(sameBytes({ t: "utf8", v: "k" }, { t: "base64", v: btoa("k") })).toBe(true);
    expect(sameBytes(b64([0xff]), b64([0xff]))).toBe(true);
    expect(sameBytes(b64([0xff]), { t: "utf8", v: "\\xff" })).toBe(false);
    expect(sameBytes({ t: "utf8", v: "a" }, { t: "utf8", v: "b" })).toBe(false);
    expect(bytesId({ t: "base64", v: btoa("k") })).toBe(bytesId({ t: "utf8", v: "k" }));
    expect(bytesId(b64([0xff]))).not.toBe(bytesId({ t: "utf8", v: "\\xff" }));
    expect(bytesId(b64([0xff]))).not.toBe(bytesId({ t: "utf8", v: "/w==" }));
  });

  it("shows text with control or format characters, or a leading quote, escaped in quotes", () => {
    const u = (v: string): IpcBytes => ({ t: "utf8", v });
    // a\nb and "a b" no longer look alike.
    expect(bytesToDisplay(u("a\nb"))).toBe('"a\\nb"');
    expect(bytesToDisplay(u("a b"))).toBe("a b");
    // The 6 characters "\xff" (quotes included) are not the binary key b"\xff".
    expect(bytesToDisplay(u('"\\xff"'))).toBe('"\\"\\\\xff\\""');
    expect(bytesToDisplay(b64([0xff]))).toBe('"\\xff"');
    expect(bytesToDisplay(u('"\\xff"'))).not.toBe(bytesToDisplay(b64([0xff])));
    // Bidi and zero-width characters (Cf), NUL and ESC (Cc) are escaped as their UTF-8 bytes;
    // printable non-ASCII text stays readable.
    expect(bytesToDisplay(u("abc\u202Edef"))).toBe('"abc\\xe2\\x80\\xaedef"');
    expect(bytesToDisplay(u("a\u200Bb"))).toBe('"a\\xe2\\x80\\x8bb"');
    expect(bytesToDisplay(u("\u0000\u001b[31m"))).toBe('"\\x00\\x1b[31m"');
    expect(bytesToDisplay(u("café\t"))).toBe('"café\\t"');
    // A quote or backslash elsewhere in plain text needs nothing.
    expect(bytesToDisplay(u('say "hi" \\o/'))).toBe('say "hi" \\o/');

    // Every escaped display reads back to the original bytes.
    for (const v of ["a\nb", '"\\xff"', "abc\u202Edef", "a\u200Bb", "\u0000\u001b[31m", "café\t", '"', "x\r\n\\\"y"]) {
      const shown = bytesToDisplay(u(v));
      expect(shown.startsWith('"')).toBe(true);
      expect(displayToBytes(shown, "escaped")).toEqual(u(v));
    }

    // Editing an existing name: plain text in text mode, anything needing escapes in escaped mode.
    expect(toEditable(u("user:1"))).toEqual({ mode: "text", text: "user:1" });
    expect(toEditable(u("\\xff"))).toEqual({ mode: "text", text: "\\xff" });
    expect(toEditable(u("a\nb"))).toEqual({ mode: "escaped", text: "a\\nb" });
    expect(toEditable(u('"q'))).toEqual({ mode: "escaped", text: '\\"q' });
    expect(toEditable(b64([0xff, 0x00]))).toEqual({ mode: "escaped", text: "\\xff\\x00" });
    for (const b of [u("a\nb"), u('"q'), u("abc\u202Edef"), b64([0xff, 0x00])]) {
      const { mode, text } = toEditable(b);
      expect(displayToBytes(text, mode)).toEqual(b);
    }
  });

  it("multi-line editors take text with newlines and tabs as is, and escape anything an editor would change", () => {
    expect(toEditableMultiline({ t: "utf8", v: '"a"\n\tb' })).toEqual({ mode: "text", text: '"a"\n\tb' });
    // \r would become \n in a textarea or CodeMirror.
    expect(toEditableMultiline({ t: "utf8", v: "a\r\nb" })).toEqual({ mode: "escaped", text: "a\\r\\nb" });
    expect(toEditableMultiline({ t: "utf8", v: "a\u2028b" })).toEqual({ mode: "escaped", text: "a\\xe2\\x80\\xa8b" });
    expect(toEditableMultiline(b64([0xff, 0x0a]))).toEqual({ mode: "escaped", text: "\\xff\\n" });
    for (const b of [{ t: "utf8", v: "a\r\nb\u202e" } as IpcBytes, b64([0xff, 0x00, 0x22])]) {
      const { mode, text } = toEditableMultiline(b);
      expect(sameBytes(displayToBytes(text, mode), b)).toBe(true);
      expect(sameBytes(displayToBytes(toEscaped(b), "escaped"), b)).toBe(true);
    }
  });

  it("measures the editable text without building it, stopping past the limit", () => {
    const cases: [IpcBytes, boolean][] = [
      [{ t: "utf8", v: "plain text\n\ttabbed" }, true],
      [{ t: "utf8", v: "plain text\n" }, false],
      [{ t: "utf8", v: "a\r\nb\u202e😀\"" }, true],
      [b64([0xff, 0x00, 0x22, 0x41, 0x0a]), true],
    ];
    for (const [b, multiline] of cases) {
      const text = (multiline ? toEditableMultiline(b) : toEditable(b)).text;
      expect(editableLength(b, multiline, 1000)).toBe(text.length);
    }
    // Escaped bytes count four characters each; counting stops just past the limit.
    const ff = b64(Array.from({ length: 3000 }, () => 0xff));
    expect(editableLength(ff, true, 20_000)).toBe(12_000);
    expect(editableLength(ff, true, 100)).toBeGreaterThan(100);
    expect(editableLength(ff, true, 100)).toBeLessThan(110);
  });

  it("takes the head of a value in the form the whole value is edited and shown in", () => {
    // The hidden character after the head still makes the head escaped and quoted.
    const text: IpcBytes = { t: "utf8", v: "abcdef\r" };
    expect(editableHead(text, 3)).toEqual({ mode: "escaped", text: "abc" });
    expect(displayHead(text, 3)).toEqual({ text: '"abc"', cut: true });
    expect(editableHead({ t: "utf8", v: "abcdef" }, 3)).toEqual({ mode: "text", text: "abc" });
    expect(displayHead({ t: "utf8", v: "ab" }, 3)).toEqual({ text: "ab", cut: false });
    // A surrogate pair is never split.
    expect(editableHead({ t: "utf8", v: "a😀b" }, 2)).toEqual({ mode: "text", text: "a" });
    // Bytes: at least the first n, escaped.
    const bin = b64([0x41, 0xff, 0x42, 0x43, 0x44, 0x45, 0x46]);
    expect(editableHead(bin, 3)).toEqual({ mode: "escaped", text: "A\\xffB" });
    expect(displayHead(bin, 3)).toEqual({ text: '"A\\xffB"', cut: true });
    expect(displayHead(bin, 100)).toEqual({ text: '"A\\xffBCDEF"', cut: false });
  });
});
