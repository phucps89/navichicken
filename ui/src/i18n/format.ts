// Locale-aware formatting for UI chrome: row counts, run times.
// Values inside data cells are always shown verbatim, never through these.
import { i18n } from "./index";

const current = () => i18n.language || "en";

export function formatNumber(n: number, lang: string = current()): string {
  return new Intl.NumberFormat(lang).format(n);
}

function unit(lang: string, unit: string, value: number, maxFraction = 0): string {
  return new Intl.NumberFormat(lang, {
    style: "unit",
    unit,
    unitDisplay: "short",
    maximumFractionDigits: maxFraction,
  }).format(value);
}

/** `38 ms`, `1.24 sec`, `2 min 5 sec`, `1 hr 2 min 5 sec` (localized). */
export function formatDuration(ms: number, lang: string = current()): string {
  if (ms < 1000) return unit(lang, "millisecond", Math.round(ms));
  if (ms < 60_000) return unit(lang, "second", ms / 1000, 2);
  const total = Math.floor(ms / 1000);
  const parts: string[] = [];
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  if (h) parts.push(unit(lang, "hour", h));
  if (m) parts.push(unit(lang, "minute", m));
  if (s) parts.push(unit(lang, "second", s));
  return parts.join(" ");
}
