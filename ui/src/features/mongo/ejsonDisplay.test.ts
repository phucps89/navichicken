import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { editTextOf, ejsonToShell, ejsonTypeLabel, parseEditText, parseEjson, replaceTopLevelValue } from "./ejsonDisplay";

/** Task 11's fixture: every BSON type as canonical Extended JSON and the Rust formatter's one-line text. */
const FIXTURE = resolve(__dirname, "../../../../crates/nc-driver-mongo/tests/fixtures/shell_syntax.json");
const pairs = JSON.parse(readFileSync(FIXTURE, "utf8")) as { canonical: unknown; shell: string }[];

describe("ejsonToShell", () => {
  it("ejsonDisplay_matches_rust_fixture", () => {
    expect(pairs.length).toBeGreaterThan(50);
    for (const { canonical, shell } of pairs) {
      // Read the way documents arrive (order-preserving), and as plain JSON.parse objects.
      expect(ejsonToShell(parseEjson(JSON.stringify(canonical)), false), JSON.stringify(canonical)).toBe(shell);
      expect(ejsonToShell(canonical, false), JSON.stringify(canonical)).toBe(shell);
    }
  });

  it("keeps field order, integer-like keys included (JSON.parse would move them first)", () => {
    const doc = parseEjson('{"b":{"$numberInt":"1"},"10":{"$numberInt":"2"},"2":{"$numberInt":"3"}}');
    expect(ejsonToShell(doc, false)).toBe('{b: 1, "10": 2, "2": 3}');
  });

  it("pretty puts fields on their own lines and keeps wrappers on one line", () => {
    const doc = parseEjson('{"_id":{"$oid":"65a1b2c3d4e5f60718293a4b"},"a":[{"$numberInt":"1"},{}],"c":{"$code":"f","$scope":{"x":[]}},"e":[]}');
    expect(ejsonToShell(doc, true)).toBe(
      ['{', '  _id: ObjectId("65a1b2c3d4e5f60718293a4b"),', "  a: [", "    1,", "    {}", "  ],", '  c: {$code: "f", $scope: {x: []}},', "  e: []", "}"].join(
        "\n",
      ),
    );
  });

  it("formats doubles like the Rust formatter, not String(n) + '.0'", () => {
    const d = (s: string) => ejsonToShell({ $numberDouble: s }, false);
    expect(d("-0.0")).toBe("-0.0");
    expect(d("1")).toBe("1.0");
    expect(d("1e300")).toBe("1e+300");
    expect(d("100000000000000000000")).toBe("100000000000000000000.0");
    expect(d("1e21")).toBe("1e+21");
    expect(d("0.000001")).toBe("0.000001");
    expect(d("1e-7")).toBe("1e-7");
  });
});

describe("ejsonTypeLabel", () => {
  it("names each BSON type", () => {
    const label = (s: string) => ejsonTypeLabel(parseEjson(s));
    expect(label('{"$oid":"65a1b2c3d4e5f60718293a4b"}')).toBe("ObjectId");
    expect(label('{"$numberLong":"1"}')).toBe("Int64");
    expect(label('{"$numberInt":"1"}')).toBe("Int32");
    expect(label('{"$numberDouble":"1.0"}')).toBe("Double");
    expect(label('{"$numberDecimal":"0.1"}')).toBe("Decimal128");
    expect(label('{"$date":{"$numberLong":"0"}}')).toBe("Date");
    expect(label('{"$binary":{"base64":"","subType":"00"}}')).toBe("Binary");
    expect(label('{"$timestamp":{"t":1,"i":2}}')).toBe("Timestamp");
    expect(label('{"$regularExpression":{"pattern":"a","options":""}}')).toBe("Regex");
    expect(label('"x"')).toBe("String");
    expect(label("true")).toBe("Boolean");
    expect(label("null")).toBe("Null");
    expect(label('{"a":1}')).toBe("Object");
    expect(label("[1]")).toBe("Array");
    expect(label('{"$minKey":1}')).toBe("MinKey");
    expect(label('{"$code":"f"}')).toBe("Code");
  });
});

describe("cell edits keep the field's type", () => {
  it("edit text and the value it reads back as", () => {
    const v = (s: string) => parseEjson(s);
    expect(editTextOf(v('"héllo"'))).toBe("héllo");
    expect(editTextOf(v('{"$numberLong":"9007199254740993"}'))).toBe("9007199254740993");
    expect(editTextOf(v('{"$numberDouble":"1.0"}'))).toBe("1.0");
    expect(editTextOf(v('{"$date":{"$numberLong":"-877"}}'))).toBe("1969-12-31T23:59:59.123Z");
    // Not edited in a cell: no single-value text for them.
    expect(editTextOf(v('{"$oid":"65a1b2c3d4e5f60718293a4b"}'))).toBeNull();
    expect(editTextOf(v("null"))).toBeNull();
    expect(editTextOf(v('{"a":1}'))).toBeNull();

    const edited = (orig: string, text: string) => {
      const r = parseEditText(v(orig), text);
      return r.ok ? ejsonToShell(r.value, false) : r.error;
    };
    expect(edited('"a"', "Bob")).toBe('"Bob"');
    expect(edited('{"$numberInt":"1"}', "2")).toBe("2");
    expect(edited('{"$numberInt":"1"}', "2.5")).toBe("int32");
    expect(edited('{"$numberInt":"1"}', "2147483648")).toBe("int32");
    expect(edited('{"$numberLong":"1"}', "9007199254740993")).toBe('NumberLong("9007199254740993")');
    expect(edited('{"$numberLong":"1"}', "9223372036854775808")).toBe("int64");
    expect(edited('{"$numberDouble":"1.0"}', "2")).toBe("2.0");
    expect(edited('{"$numberDouble":"1.0"}', "abc")).toBe("double");
    expect(edited('{"$numberDecimal":"0.1"}', "0.10")).toBe('NumberDecimal("0.10")');
    expect(edited("true", "false")).toBe("false");
    expect(edited("true", "no")).toBe("bool");
    expect(edited('{"$date":{"$numberLong":"0"}}', "2024-01-02T03:04:05.006Z")).toBe('ISODate("2024-01-02T03:04:05.006Z")');
    // A date without a time zone would be read in local time: refused.
    expect(edited('{"$date":{"$numberLong":"0"}}', "2024-01-02T03:04:05")).toBe("date");
  });
});

describe("replaceTopLevelValue", () => {
  const text = [
    "{",
    '  _id: ObjectId("65a1b2c3d4e5f60718293a4b"),',
    '  "a.b": /[}"]\\/x/i,',
    '  s: "q\\"}, \\"a.b\\": 1",',
    "  n: {x: [1, {y: NumberLong(\"2\")}]},",
    '  "$k": 2.5',
    "}",
  ].join("\n");

  it("replaces only that key's value, leaving every other byte as it was", () => {
    expect(replaceTopLevelValue(text, "a.b", '"new"')).toBe(text.replace('/[}"]\\/x/i', '"new"'));
    expect(replaceTopLevelValue(text, "$k", "3.0")).toBe(text.replace("2.5", "3.0"));
  });

  it("refuses text it cannot follow or a key it does not hold", () => {
    expect(() => replaceTopLevelValue(text, "missing", "1")).toThrow();
    expect(() => replaceTopLevelValue("{a: ", "a", "1")).toThrow();
  });
});
