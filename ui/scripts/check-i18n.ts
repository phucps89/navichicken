// Compares the flattened key sets of src/i18n/vi.json and en.json and exits 1
// when they differ (or a leaf is not a non-empty string). Run by `pnpm test`.
// Plain TypeScript run directly by Node (type stripping): no enums/namespaces.
import { readFileSync } from "node:fs";
import { fileURLToPath, pathToFileURL } from "node:url";

/** `{ a: { b: "x" } }` → `["a.b"]`. Every leaf is listed, whatever its type. */
export function flattenKeys(value: unknown, prefix = ""): string[] {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    return prefix ? [prefix] : [];
  }
  return Object.entries(value as Record<string, unknown>).flatMap(([k, v]) =>
    flattenKeys(v, prefix ? `${prefix}.${k}` : k),
  );
}

function leaf(value: unknown, path: string): unknown {
  return path.split(".").reduce<unknown>((v, k) => (v as Record<string, unknown> | undefined)?.[k], value);
}

export interface CheckResult {
  ok: boolean;
  problems: string[];
}

/** `files` maps a language (`vi`, `en`) to its parsed JSON. */
export function compareKeySets(files: Record<string, unknown>): CheckResult {
  const problems: string[] = [];
  const keys = Object.fromEntries(
    Object.entries(files).map(([lang, json]) => [lang, new Set(flattenKeys(json))]),
  );
  const langs = Object.keys(files);
  for (const lang of langs) {
    for (const other of langs) {
      if (other === lang) continue;
      for (const k of [...keys[lang]!].sort()) {
        if (!keys[other]!.has(k)) problems.push(`${other}.json is missing ${k}`);
      }
    }
  }
  for (const lang of langs) {
    for (const k of [...keys[lang]!].sort()) {
      const v = leaf(files[lang], k);
      if (typeof v !== "string" || v.trim() === "") {
        problems.push(`${lang}.json: ${k} is not a non-empty string`);
      }
    }
  }
  return { ok: problems.length === 0, problems };
}

function main(): void {
  const dir = new URL("../src/i18n/", import.meta.url);
  const files: Record<string, unknown> = {};
  for (const lang of ["vi", "en"]) {
    const path = fileURLToPath(new URL(`${lang}.json`, dir));
    files[lang] = JSON.parse(readFileSync(path, "utf8"));
  }
  const result = compareKeySets(files);
  if (!result.ok) {
    for (const p of result.problems) console.error(`check-i18n: ${p}`);
    process.exit(1);
  }
  console.log(`check-i18n: vi.json and en.json have the same ${flattenKeys(files.en).length} keys`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main();
}
