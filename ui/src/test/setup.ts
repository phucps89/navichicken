import "@testing-library/jest-dom/vitest";
import { clearMocks, mockWindows } from "@tauri-apps/api/mocks";
import { cleanup } from "@testing-library/react";
import { afterEach, beforeEach, vi } from "vitest";

// jsdom has no ResizeObserver; react-resizable-panels needs one.
class NoopResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}
globalThis.ResizeObserver ??= NoopResizeObserver as unknown as typeof ResizeObserver;

// jsdom does not lay out text; CodeMirror measures ranges when it scrolls the cursor into view.
const noRects = () => ({ length: 0, item: () => null, [Symbol.iterator]: [][Symbol.iterator] }) as unknown as DOMRectList;
Range.prototype.getClientRects ??= noRects;
Range.prototype.getBoundingClientRect ??= () => new DOMRect();

// jsdom has no canvas: Glide Data Grid is replaced by a table built from the same cells.
vi.mock("@glideapps/glide-data-grid", async (importOriginal) => {
  const actual = await importOriginal<typeof import("@glideapps/glide-data-grid")>();
  const { MockDataEditor } = await import("./glideMock");
  return { ...actual, DataEditor: MockDataEditor };
});

// The app always runs in its window ("main"); the window API needs to know it.
beforeEach(() => {
  mockWindows("main");
});

afterEach(() => {
  cleanup();
  clearMocks();
});
