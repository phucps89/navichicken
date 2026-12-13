import { afterEach, describe, expect, it, vi } from "vitest";
import { dialogOpen, handleShortcuts, isWebviewKey, matches, setMacForTests, shortcutLabel } from "./shortcuts";

function key(init: KeyboardEventInit) {
  return new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
}

afterEach(() => {
  setMacForTests(null);
  document.body.innerHTML = "";
});

describe("shortcut registry", () => {
  it("uses ⌘ on macOS and Ctrl elsewhere", () => {
    setMacForTests(true);
    expect(matches("grid.apply", key({ key: "s", metaKey: true }))).toBe(true);
    expect(matches("grid.apply", key({ key: "s", ctrlKey: true }))).toBe(false);
    expect(shortcutLabel("grid.apply")).toBe("⌘S");
    expect(shortcutLabel("grid.discard")).toBe("⌘⇧Z");
    expect(shortcutLabel("grid.delete_rows")).toBe("⌘⌫");
    expect(shortcutLabel("global.shortcuts")).toBe("⌘/");

    setMacForTests(false);
    expect(matches("grid.apply", key({ key: "s", ctrlKey: true }))).toBe(true);
    expect(matches("grid.apply", key({ key: "s", metaKey: true }))).toBe(false);
    expect(shortcutLabel("grid.apply")).toBe("Ctrl+S");
    expect(shortcutLabel("grid.discard")).toBe("Ctrl+Shift+Z");
    expect(shortcutLabel("grid.delete_rows")).toBe("Ctrl+Delete");
    expect(shortcutLabel("grid.refresh")).toBe("Ctrl+R / F5");
  });

  it("platform-only keys and exact modifiers", () => {
    setMacForTests(false);
    expect(matches("grid.delete_rows", key({ key: "Delete", ctrlKey: true }))).toBe(true);
    expect(matches("grid.delete_rows", key({ key: "Backspace", ctrlKey: true }))).toBe(false);
    setMacForTests(true);
    expect(matches("grid.delete_rows", key({ key: "Backspace", metaKey: true }))).toBe(true);
    expect(matches("grid.delete_rows", key({ key: "Delete", metaKey: true }))).toBe(false);
    // Shift is part of the combination: ⌘Z is not ⌘⇧Z, ⌘⇧S is not ⌘S.
    expect(matches("grid.discard", key({ key: "z", metaKey: true }))).toBe(false);
    expect(matches("grid.discard", key({ key: "Z", metaKey: true, shiftKey: true }))).toBe(true);
    expect(matches("grid.apply", key({ key: "S", metaKey: true, shiftKey: true }))).toBe(false);
    // F5 alone; with a modifier it is not the refresh key.
    expect(matches("grid.refresh", key({ key: "F5" }))).toBe(true);
    expect(matches("grid.refresh", key({ key: "F5", metaKey: true }))).toBe(false);
    expect(isWebviewKey(key({ key: "r", metaKey: true }))).toBe(true);
    expect(isWebviewKey(key({ key: "x", metaKey: true }))).toBe(false);
  });

  it("runs the bound action and keeps the key from the webview, but never under a dialog", () => {
    setMacForTests(false);
    const apply = vi.fn();
    const e = key({ key: "s", ctrlKey: true });
    expect(handleShortcuts(e, { "grid.apply": apply, "grid.add_row": undefined })).toBe(true);
    expect(apply).toHaveBeenCalledOnce();
    expect(e.defaultPrevented).toBe(true);
    // Unbound or other keys: nothing.
    expect(handleShortcuts(key({ key: "i", ctrlKey: true }), { "grid.add_row": undefined })).toBe(false);

    const dialog = document.createElement("div");
    dialog.setAttribute("role", "dialog");
    document.body.append(dialog);
    expect(dialogOpen()).toBe(true);
    expect(handleShortcuts(key({ key: "s", ctrlKey: true }), { "grid.apply": apply })).toBe(false);
    expect(apply).toHaveBeenCalledOnce();
  });
});
