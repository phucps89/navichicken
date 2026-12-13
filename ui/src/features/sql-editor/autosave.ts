// Autosave of the editor tabs: debounced saves, run one at a time, and a flush.
import { create } from "zustand";
import { type Tab, useTabs } from "@/app/tabsStore";
import { commands, type EditorTab_Deserialize, type EditorTab_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/** Editor tabs are saved this long after the last change. */
export const AUTOSAVE_MS = 3000;
/** ...and at the latest this long after the first unsaved change, so typing without a pause still saves every 3 s. */
export const AUTOSAVE_MAX_WAIT_MS = 3000;

/**
 * The stored form of the editor tabs: SQL tabs only, in order, text and
 * cursor (never a secret), and a saved query's database found missing (a
 * re-save after a restart still keeps the query on it).
 */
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
      saved_query_id: t.savedQueryId ?? null,
      missing_database: t.missingDatabase ?? null,
      missing_dismissed: t.missingDismissed ?? false,
      kind: "sql",
    }));
}

/** The stored tabs this build restores, in order: SQL tabs only for now (Mongo tab kinds come with their editors). */
export function fromEditorTabs(tabs: EditorTab_Serialize[]): Tab[] {
  return tabs.filter((t) => t.kind === "sql").map(fromEditorTab);
}

/** A stored SQL tab as an open tab. */
export function fromEditorTab(t: EditorTab_Serialize): Tab {
  return {
    id: t.id,
    kind: "sql",
    title: t.title,
    connId: t.connection_id,
    database: t.database,
    content: t.content,
    cursor: t.cursor,
    savedQueryId: t.saved_query_id ?? undefined,
    missingDatabase: t.missing_database ?? undefined,
    missingDismissed: t.missing_dismissed || undefined,
  };
}

/**
 * The last autosave problem, shown by the tab area. `load`: the saved tabs
 * could not be read, and nothing is saved (it would overwrite them).
 */
export const useAutosaveError = create<{ error: unknown; phase: "load" | "save" | null }>(() => ({
  error: null,
  phase: null,
}));

let timer: ReturnType<typeof setTimeout> | null = null;
/** When the oldest unsaved change was scheduled (`Date.now()`), `null` when nothing is pending. */
let pendingSince: number | null = null;
/** Saves run one after another, so an older one never lands last. */
let saving: Promise<void> = Promise.resolve();

/** Saves the tabs now (cancelling the pending save). */
function saveNow(): Promise<void> {
  cancelSave();
  const { tabs, profileId } = useTabs.getState();
  if (profileId === null) return saving;
  const payload = toEditorTabs(tabs);
  saving = saving
    .then(() => call(commands.saveTabs(payload)))
    .then(
      () => useAutosaveError.setState({ error: null, phase: null }),
      (error: unknown) => useAutosaveError.setState({ error, phase: "save" }),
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

/** Saves [`AUTOSAVE_MS`] after the last call, but no later than [`AUTOSAVE_MAX_WAIT_MS`] after the first pending one. */
export function scheduleSave(): void {
  const now = Date.now();
  pendingSince ??= now;
  const delay = Math.min(AUTOSAVE_MS, pendingSince + AUTOSAVE_MAX_WAIT_MS - now);
  if (timer) clearTimeout(timer);
  timer = setTimeout(() => void saveNow(), Math.max(0, delay));
}

/** Drops a pending save (the tabs are being replaced). */
export function cancelSave(): void {
  if (timer) clearTimeout(timer);
  timer = null;
  pendingSince = null;
}
