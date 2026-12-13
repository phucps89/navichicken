/**
 * Text folded for matching: lower case, without diacritics ("Khách" →
 * "khach", "Đà Nẵng" → "da nang"), so a filter typed without accents finds
 * names written with them.
 */
export function fold(text: string): string {
  return text
    .normalize("NFD")
    .replace(/\p{Diacritic}/gu, "")
    .replace(/[đĐ]/g, "d")
    .toLowerCase();
}

/** `text` contains `needle` (already folded, non-empty), ignoring case and diacritics. */
export function foldedIncludes(text: string, needle: string): boolean {
  return fold(text).includes(needle);
}
