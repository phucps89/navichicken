import type { KeyboardEvent as ReactKeyboardEvent } from "react";

/**
 * Every keyboard shortcut of the app, in one place: what keys trigger it,
 * how it is shown (⌘ on macOS, Ctrl elsewhere) and where it applies. The
 * handlers (`handleShortcuts`) and the "Keyboard shortcuts" dialog both read
 * this table, so a key is never checked anywhere else.
 */

export type ShortcutArea = "global" | "grid" | "tree" | "editor";

interface Combo {
  /** `KeyboardEvent.key`; letters lower-case. */
  key: string;
  /** ⌘ on macOS, Ctrl elsewhere. */
  mod?: boolean;
  shift?: boolean;
  /** Only on this platform. */
  platform?: "mac" | "other";
}

interface ShortcutDef {
  area: ShortcutArea;
  combos: Combo[];
}

export const SHORTCUTS = {
  "global.new_query": { area: "global", combos: [{ key: "t", mod: true }] },
  "global.close_tab": { area: "global", combos: [{ key: "w", mod: true }] },
  "global.quick_open": { area: "global", combos: [{ key: "p", mod: true }] },
  "global.shortcuts": { area: "global", combos: [{ key: "/", mod: true }] },
  "grid.apply": { area: "grid", combos: [{ key: "s", mod: true }] },
  "grid.refresh": { area: "grid", combos: [{ key: "r", mod: true }, { key: "F5" }] },
  "grid.discard": { area: "grid", combos: [{ key: "z", mod: true, shift: true }] },
  "grid.add_row": { area: "grid", combos: [{ key: "i", mod: true }] },
  "grid.delete_rows": {
    area: "grid",
    combos: [
      { key: "Backspace", mod: true, platform: "mac" },
      { key: "Delete", mod: true, platform: "other" },
    ],
  },
  "grid.copy_insert": { area: "grid", combos: [{ key: "c", mod: true, shift: true }] },
  "grid.copy_rows": { area: "grid", combos: [{ key: "c", mod: true }] },
  "grid.select_all": { area: "grid", combos: [{ key: "a", mod: true }] },
  // In a grid (the SQL editor keeps ⌘/Ctrl+F for its own search: its keys never reach the grid).
  "grid.find": { area: "grid", combos: [{ key: "f", mod: true }] },
  "tree.refresh": { area: "tree", combos: [{ key: "F5" }, { key: "r", mod: true }] },
  "tree.open": { area: "tree", combos: [{ key: "Enter" }] },
  // Handled by the CodeMirror keymap (editorSetup.ts); listed for the dialog.
  "editor.run_statement": { area: "editor", combos: [{ key: "Enter", mod: true }] },
  "editor.run_all": { area: "editor", combos: [{ key: "Enter", mod: true, shift: true }] },
  "editor.format": { area: "editor", combos: [{ key: "f", mod: true, shift: true }] },
  "editor.save": { area: "editor", combos: [{ key: "s", mod: true }] },
  "editor.toggle_comment": { area: "editor", combos: [{ key: "/", mod: true }] },
} satisfies Record<string, ShortcutDef>;

export type ShortcutId = keyof typeof SHORTCUTS;

export const SHORTCUT_AREAS: ShortcutArea[] = ["global", "grid", "tree", "editor"];

let macOverride: boolean | null = null;

/** Whether the modifier is ⌘ (macOS) rather than Ctrl. */
export function isMac(): boolean {
  return macOverride ?? /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);
}

/** Tests only: pretend to run on macOS (`true`), elsewhere (`false`) or detect (`null`). */
export function setMacForTests(mac: boolean | null) {
  macOverride = mac;
}

type AnyKeyboardEvent = KeyboardEvent | ReactKeyboardEvent;

function combos(id: ShortcutId): Combo[] {
  const mac = isMac();
  return (SHORTCUTS[id].combos as Combo[]).filter((c) => !c.platform || (c.platform === "mac") === mac);
}

function comboMatches(c: Combo, e: AnyKeyboardEvent): boolean {
  const mac = isMac();
  const mod = mac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
  const noMod = !e.metaKey && !e.ctrlKey;
  if (e.altKey || (c.mod ? !mod : !noMod) || e.shiftKey !== (c.shift === true)) return false;
  return c.key.length === 1 ? e.key.toLowerCase() === c.key : e.key === c.key;
}

/** Whether `e` is one of the key combinations of `id` on this platform. */
export function matches(id: ShortcutId, e: AnyKeyboardEvent): boolean {
  return combos(id).some((c) => comboMatches(c, e));
}

function keyName(key: string, mac: boolean): string {
  if (key === "Backspace") return mac ? "⌫" : "Backspace";
  if (key === "Enter") return mac ? "↩" : "Enter";
  return key.length === 1 ? key.toUpperCase() : key;
}

function comboLabel(c: Combo): string {
  const mac = isMac();
  const parts = [...(c.mod ? [mac ? "⌘" : "Ctrl"] : []), ...(c.shift ? [mac ? "⇧" : "Shift"] : []), keyName(c.key, mac)];
  return mac ? parts.join("") : parts.join("+");
}

/** The keys of `id` as shown to the user: `⌘S`, `Ctrl+Shift+Z`, `⌘R / F5`. */
export function shortcutLabel(id: ShortcutId): string {
  return combos(id).map(comboLabel).join(" / ");
}

/** A modal dialog (or alert dialog) is open: shortcuts would act behind it. */
export function dialogOpen(): boolean {
  return document.querySelector('[role="dialog"], [role="alertdialog"]') !== null;
}

/** The key goes to a text field (typing there must not trigger shortcuts). */
export function isTextTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return target.isContentEditable || target.matches("input, textarea, select");
}

/**
 * Runs the action bound to the first shortcut `e` matches; `undefined`
 * actions are skipped. Nothing runs while a dialog is open. A handled key
 * is kept from the webview and from handlers further along. Returns whether
 * an action ran.
 */
export function handleShortcuts(e: AnyKeyboardEvent, bindings: Partial<Record<ShortcutId, () => void>>): boolean {
  for (const [id, action] of Object.entries(bindings) as [ShortcutId, (() => void) | undefined][]) {
    if (!action || !matches(id, e)) continue;
    if (dialogOpen()) return false;
    e.preventDefault();
    e.stopPropagation();
    action();
    return true;
  }
  return false;
}

/**
 * Keys the webview would act on itself (⌘/Ctrl+R and F5 reload the app,
 * ⌘/Ctrl+S saves the page): never let them through, whatever has focus.
 */
export function isWebviewKey(e: KeyboardEvent): boolean {
  return matches("grid.refresh", e) || matches("grid.apply", e);
}
