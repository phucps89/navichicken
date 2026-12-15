/**
 * Pure XPath builders of the E2E helpers (ui/e2e/helpers.ts), kept free of
 * @wdio imports so that vitest can evaluate them (src/test/e2eXpath.test.ts).
 */

/** `text` as an XPath string literal. */
export function lit(text: string): string {
  if (!text.includes("'")) return `'${text}'`;
  if (!text.includes('"')) return `"${text}"`;
  return `concat('${text.split("'").join(`', "'", '`)}')`;
}

/** Re-roots a `.//step` expression (relative to a scope) at the page: `//step`. */
export function pageWide(scoped: string): string {
  if (!scoped.startsWith(".//")) throw new Error(`not a scoped XPath: ${scoped}`);
  return scoped.slice(1);
}

/** A button whose visible text is exactly `text`, relative to a scope. */
export function buttonXpath(text: string): string {
  return `.//button[normalize-space()=${lit(text)}]`;
}

/** Any element whose text is exactly `text`, relative to a scope. */
export function textXpath(text: string): string {
  return `.//*[normalize-space()=${lit(text)}]`;
}
