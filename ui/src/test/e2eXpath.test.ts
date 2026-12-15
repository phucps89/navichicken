import { describe, expect, it } from "vitest";
import { buttonXpath, lit, pageWide, textXpath } from "./e2eXpath";

const TEXTS = ["Save", "Don't save", `Say "hi"`, `It's "quoted"`];

function evaluate(xpath: string, root: Node): Element[] {
  const result = document.evaluate(xpath, root, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null);
  return Array.from({ length: result.snapshotLength }, (_, i) => result.snapshotItem(i) as Element);
}

describe("e2e XPath builders", () => {
  for (const text of TEXTS) {
    describe(text, () => {
      const host = document.createElement("div");
      const wrap = document.createElement("section");
      const btn = document.createElement("button");
      btn.textContent = `  ${text}  `;
      const label = document.createElement("span");
      label.textContent = text;
      const other = document.createElement("button");
      other.textContent = "Other";
      wrap.append(btn, label, other);
      host.append(wrap);
      document.body.append(host);

      it("scoped expressions match the intended element", () => {
        expect(evaluate(buttonXpath(text), wrap)).toEqual([btn]);
        expect(evaluate(textXpath(text), wrap)).toContain(label);
      });

      it("page-wide expressions are valid and match the intended element", () => {
        expect(evaluate(pageWide(buttonXpath(text)), document)).toEqual([btn]);
        expect(evaluate(pageWide(textXpath(text)), document)).toContain(label);
      });

      it("lit() round-trips the text", () => {
        const got = document.evaluate(lit(text), document, null, XPathResult.STRING_TYPE, null).stringValue;
        expect(got).toBe(text);
      });
    });
  }

  it("pageWide never yields a triple slash", () => {
    expect(pageWide(buttonXpath("x")).startsWith("//button")).toBe(true);
    expect(() => pageWide("//button")).toThrow();
  });
});
