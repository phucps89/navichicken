// Autosave of the editor and designer tabs: debounced saves, run one at a time, and a flush.
import { create } from "zustand";
import { type Tab, useTabs } from "@/app/tabsStore";
import { defaultTabState, type MongoTabState, parseTabState, serializeTabState } from "@/features/mongo/mongoTabState";
import { parseObjectEdit, serializeObjectEdit } from "@/features/object-editor/objectEditState";
import { parseDesignState, serializeDesignState } from "@/features/table-design/designTabState";
import { commands, type EditorTab_Deserialize, type EditorTab_Serialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/** Editor tabs are saved this long after the last change. */
export const AUTOSAVE_MS = 3000;
/** ...and at the latest this long after the first unsaved change, so typing without a pause still saves every 3 s. */
export const AUTOSAVE_MAX_WAIT_MS = 3000;

/** Tab kinds that are autosaved, as their stored kind. */
type StoredKind = "sql" | "mongo_query" | "mongo_collection" | "table_design" | "object_edit";

const STORED: string[] = ["sql", "mongo_query", "mongo_collection", "table_design", "object_edit"] satisfies StoredKind[];

/** A designer or object tab without its draft has nothing to store (and must not become a SQL row). */
function isStored(tab: Tab): tab is Tab & { kind: StoredKind } {
  if (tab.kind === "table_design") return tab.design !== undefined;
  if (tab.kind === "object_edit") return tab.objectEdit !== undefined;
  return STORED.includes(tab.kind);
}

/** A Mongo tab's state: its own, else the defaults on its collection. */
function mongoStateOf(tab: Tab): MongoTabState {
  return tab.mongoState ?? defaultTabState(tab.target ?? { database: tab.database ?? "", collection: "" });
}

/**
 * The stored form of the editor tabs, in order (never a secret). SQL tabs:
 * text and cursor, and a saved query's database found missing (a re-save
 * after a restart still keeps the query on it). Mongo query and collection
 * tabs: their state (collection, query texts) as `content`, on its database;
 * designer and object editor tabs: their draft the same way. Table, DDL and Redis tabs are not stored.
 */
export function toEditorTabs(tabs: Tab[]): EditorTab_Deserialize[] {
  return tabs.filter(isStored).map((t, position) => {
    const common = {
      id: t.id,
      position,
      title: t.title,
      connection_id: t.connId,
      saved_query_id: null,
      missing_database: null,
      missing_dismissed: false,
    };
    if (t.kind === "table_design" && t.design) {
      return { ...common, database: t.design.table.database, content: serializeDesignState(t.design), cursor: 0, kind: t.kind };
    }
    if (t.kind === "object_edit" && t.objectEdit) {
      return { ...common, database: t.objectEdit.edit.database, content: serializeObjectEdit(t.objectEdit), cursor: 0, kind: t.kind };
    }
    if (t.kind === "mongo_query" || t.kind === "mongo_collection") {
      const state = mongoStateOf(t);
      return { ...common, database: state.target.database, content: serializeTabState(state), cursor: 0, kind: t.kind };
    }
    return {
      ...common,
      database: t.database ?? null,
      content: t.content ?? "",
      cursor: t.cursor ?? 0,
      saved_query_id: t.savedQueryId ?? null,
      missing_database: t.missingDatabase ?? null,
      missing_dismissed: t.missingDismissed ?? false,
      kind: "sql",
    };
  });
}

/**
 * The stored tabs this build restores, in order. A row it cannot use (a
 * kind it does not know, a Mongo tab whose collection or a draft that cannot
 * be read back) is skipped; the others are restored.
 */
export function fromEditorTabs(tabs: EditorTab_Serialize[]): Tab[] {
  return tabs.map(fromEditorTab).filter((t): t is Tab => t !== null);
}

/** Opens a profile's stored tabs, remembering the rows that could not be read so no save removes them. */
export function restoreTabs(profileId: string, stored: EditorTab_Serialize[]): void {
  const unreadable = stored.filter((t) => fromEditorTab(t) === null).map((t) => t.id);
  useTabs.getState().restore(profileId, fromEditorTabs(stored), unreadable);
}

/** A stored tab as an open tab; `null` when it cannot be restored. */
export function fromEditorTab(t: EditorTab_Serialize): Tab | null {
  // The kind as stored: it may come from a newer build.
  const kind: string = t.kind;
  if (kind === "mongo_query" || kind === "mongo_collection") {
    const mongoState = parseTabState(t.content, { database: t.database ?? "", collection: "" });
    if (mongoState.target.collection === "") return null;
    return {
      id: t.id,
      kind,
      title: t.title,
      connId: t.connection_id,
      database: mongoState.target.database,
      target: mongoState.target,
      mongoState,
    };
  }
  const restored = { id: t.id, title: t.title, connId: t.connection_id, restored: true };
  if (kind === "table_design") {
    const design = parseDesignState(t.content);
    return design && { ...restored, kind, database: design.table.database, design };
  }
  if (kind === "object_edit") {
    const objectEdit = parseObjectEdit(t.content);
    return objectEdit && { ...restored, kind, database: objectEdit.edit.database, objectEdit };
  }
  if (kind !== "sql") return null;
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
let saving: Promise<boolean> = Promise.resolve(true);

/** Saves the tabs now (cancelling the pending save); `false` when that failed. */
function saveNow(): Promise<boolean> {
  cancelSave();
  const { tabs, profileId, unreadable } = useTabs.getState();
  if (profileId === null) return saving;
  const payload = toEditorTabs(tabs);
  saving = saving
    .then(() => call(commands.saveTabs(payload, unreadable)))
    .then(
      () => {
        useAutosaveError.setState({ error: null, phase: null });
        return true;
      },
      (error: unknown) => {
        useAutosaveError.setState({ error, phase: "save" });
        return false;
      },
    );
  return saving;
}

/**
 * Saves pending tab changes now and waits for every save to finish. Call it
 * before switching profiles, so no save lands in the next profile. `false`:
 * the latest save failed (`useAutosaveError` says why), so what is stored is
 * not what is open.
 */
export function flushTabs(): Promise<boolean> {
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
