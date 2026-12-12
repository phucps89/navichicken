import type { Theme } from "@/ipc/bindings";

const DARK_QUERY = "(prefers-color-scheme: dark)";

export function resolveTheme(setting: Theme, prefersDark: boolean): "light" | "dark" {
  if (setting === "system") return prefersDark ? "dark" : "light";
  return setting;
}

/**
 * Applies the theme to `<html>` (`dark` class). With `system` it keeps following
 * `prefers-color-scheme`; call the returned function to stop.
 */
export function applyTheme(setting: Theme): () => void {
  const media = typeof window.matchMedia === "function" ? window.matchMedia(DARK_QUERY) : null;
  const update = () => {
    const dark = resolveTheme(setting, media?.matches ?? false) === "dark";
    document.documentElement.classList.toggle("dark", dark);
  };
  update();
  if (setting !== "system" || !media) return () => {};
  media.addEventListener("change", update);
  return () => media.removeEventListener("change", update);
}
