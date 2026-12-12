import { afterEach, describe, expect, it, vi } from "vitest";
import { applyTheme, resolveTheme } from "./theme";

function mockMatchMedia(dark: boolean) {
  const listeners = new Set<() => void>();
  const mql = {
    matches: dark,
    addEventListener: (_: string, l: () => void) => listeners.add(l),
    removeEventListener: (_: string, l: () => void) => listeners.delete(l),
  };
  vi.stubGlobal("matchMedia", () => mql);
  return {
    set(d: boolean) {
      mql.matches = d;
      listeners.forEach((l) => l());
    },
    listeners,
  };
}

afterEach(() => {
  vi.unstubAllGlobals();
  document.documentElement.classList.remove("dark");
});

describe("theme", () => {
  it("explicit setting overrides the system preference", () => {
    expect(resolveTheme("system", true)).toBe("dark");
    expect(resolveTheme("system", false)).toBe("light");
    expect(resolveTheme("light", true)).toBe("light");
    expect(resolveTheme("dark", false)).toBe("dark");
  });

  it("system theme follows prefers-color-scheme changes until cleaned up", () => {
    const media = mockMatchMedia(false);
    const stop = applyTheme("system");
    expect(document.documentElement.classList.contains("dark")).toBe(false);
    media.set(true);
    expect(document.documentElement.classList.contains("dark")).toBe(true);
    stop();
    expect(media.listeners.size).toBe(0);
  });

  it("explicit theme ignores the system preference", () => {
    mockMatchMedia(true);
    applyTheme("light")();
    expect(document.documentElement.classList.contains("dark")).toBe(false);
    applyTheme("dark")();
    expect(document.documentElement.classList.contains("dark")).toBe(true);
  });
});
