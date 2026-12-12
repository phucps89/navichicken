// Autosave of the editor tabs: debounced saves, run one at a time, and a flush.
import { create } from "zustand";
import { type Tab, useTabs } from "@/app/tabsStore";
import { commands, type EditorTab_Deserialize, type EditorTab_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/** Editor tabs are saved this long after the last change (spec: every 3 s). */
export const AUTOSAVE_MS = 3000;

/** The stored form of the editor tabs: SQL tabs only, in order, text and cursor (never a secret). */
export function toEditorTabs(tabs: Tab[]): EditorTab_Deserialize[] {
  return tabs
    .filter((t) => t.kind === "sql")
    .map((t, position) => ({
      id: t.id,
      position,
      title: t.title,
      connection_id: t.connId,
      database: t.database ?? null,
      content: t.content ?? "",
      cursor: t.cursor ?? 0,
    }));
}

export function fromEditorTab(t: EditorTab_Serialize): Tab {
  return {
    id: t.id,
    kind: "sql",
    title: t.title,
    connId: t.connection_id,
    database: t.database,
    content: t.content,
    cursor: t.cursor,
  };
}

/** The last save or restore error (shown by the tab area), `null` when fine. */
export const useAutosaveError = create<{ error: unknown }>(() => ({ error: null }));

let timer: ReturnType<typeof setTimeout> | null = null;
/** Saves run one after another, so an older one never lands last. */
let saving: Promise<void> = Promise.resolve();

/** Saves the tabs now (cancelling the pending save). */
function saveNow(): Promise<void> {
  if (timer) clearTimeout(timer);
  timer = null;
  const { tabs, profileId } = useTabs.getState();
  if (profileId === null) return saving;
  const payload = toEditorTabs(tabs);
  saving = saving
    .then(() => call(commands.saveTabs(payload)))
    .then(
      () => useAutosaveError.setState({ error: null }),
      (error: unknown) => useAutosaveError.setState({ error }),
    );
  return saving;
}

/**
 * Saves pending tab changes now and waits for every save to finish. Call it
 * before switching profiles, so no save lands in the next profile.
 */
export function flushTabs(): Promise<void> {
  return timer ? saveNow() : saving;
}

/** Saves [`AUTOSAVE_MS`] after the last call. */
export function scheduleSave(): void {
  if (timer) clearTimeout(timer);
  timer = setTimeout(() => void saveNow(), AUTOSAVE_MS);
}

/** Drops a pending save (the tabs are being replaced). */
export function cancelSave(): void {
  if (timer) clearTimeout(timer);
  timer = null;
}
