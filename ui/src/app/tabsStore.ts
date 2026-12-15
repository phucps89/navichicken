import { create } from "zustand";
import { defaultTabState, type MongoTabState } from "@/features/mongo/mongoTabState";
import type { DocTarget, ObjectRef_Serialize, TableRef_Serialize } from "@/ipc/bindings";

export type TabKind = "sql" | "table" | "ddl" | "redis" | "mongo_collection" | "mongo_query";

/**
 * One tab of the workspace. `sql`, `mongo_query` and `mongo_collection` tabs
 * are autosaved and restored; the others are not.
 */
export interface Tab {
  id: string;
  kind: TabKind;
  title: string;
  /** `null` only for a restored tab whose connection was deleted. */
  connId: string | null;
  database?: string | null;
  /** Editor text (`sql`). */
  content?: string;
  /** Cursor, in UTF-16 code units (CodeMirror's offsets). */
  cursor?: number;
  /** The saved query this tab's text was saved as; later saves update it. */
  savedQueryId?: string;
  /**
   * `database` comes from a saved query and may no longer exist: checked
   * before the tab's session opens (then the connection's default is used).
   * Not kept across restarts.
   */
  verifyDatabase?: boolean;
  /**
   * The saved query's database that no longer existed (the tab is on the
   * connection's default instead; a re-save keeps it). Kept across restarts.
   */
  missingDatabase?: string;
  /** The warning about `missingDatabase` was dismissed. Kept across restarts. */
  missingDismissed?: boolean;
  /** The table a `table` tab shows. */
  table?: TableRef_Serialize;
  /** The object a `ddl` tab shows. */
  object?: ObjectRef_Serialize;
  /** The database a `redis` tab browses. */
  redisDb?: number;
  /**
   * The collection a `mongo_collection` tab shows (a `mongo_query` tab's
   * current one). Always equal to `mongoState.target` when both are set:
   * `update` and `updateMongoState` change them together (`mongoTarget`
   * reads it).
   */
  target?: DocTarget;
  /** What a Mongo tab is asking (query bar / editor texts); autosaved with it. */
  mongoState?: MongoTabState;
  /** What a `mongo_collection` tab shows: its documents (the default) or its indexes. Not stored. */
  mongoView?: "documents" | "indexes";
}

export type NewTab = Omit<Tab, "id"> & { id?: string };

interface TabsState {
  tabs: Tab[];
  activeId: string | null;
  /** The profile these tabs belong to (`null` before they are restored). */
  profileId: string | null;
  /**
   * Opens a tab and activates it; a table, object, Redis database or Mongo
   * collection already open is activated instead. Returns its id.
   */
  open: (tab: NewTab) => string;
  close: (id: string) => void;
  /** Closes every tab except `id`, and activates `id`. */
  closeOthers: (id: string) => void;
  /** Closes the tabs after `id` in the strip. */
  closeToRight: (id: string) => void;
  /** Closes the tabs before `id` in the strip. */
  closeToLeft: (id: string) => void;
  closeAll: () => void;
  /** Moves tab `id` so that it ends up at position `toIndex` (clamped). */
  move: (id: string, toIndex: number) => void;
  activate: (id: string) => void;
  /**
   * Changes tab `id`. A Mongo tab's target lives in `target` and
   * `mongoState.target`: a patch setting either sets both (and `database`).
   */
  update: (id: string, patch: Partial<Omit<Tab, "id" | "kind">>) => void;
  /**
   * Changes part of a Mongo tab's `mongoState` (a new target goes to
   * `target` too); a tab with only a `target` gets a state from it.
   */
  updateMongoState: (id: string, patch: Partial<MongoTabState>) => void;
  /** Replaces every tab (start-up, profile switch). */
  restore: (profileId: string | null, tabs: Tab[]) => void;
}

/** The collection a Mongo tab is on (`mongoState.target`, else `target`). */
export function mongoTarget(tab: Tab): DocTarget | undefined {
  return tab.mongoState?.target ?? tab.target;
}

/** `tab` with `patch` applied, its two copies of the Mongo target kept equal. */
function patched(tab: Tab, patch: Partial<Omit<Tab, "id" | "kind">>): Tab {
  const next = { ...tab, ...patch };
  const target = patch.mongoState?.target ?? patch.target;
  if (!target) return next;
  return {
    ...next,
    target,
    database: target.database,
    ...(next.mongoState ? { mongoState: { ...next.mongoState, target } } : {}),
  };
}

function sameRef(a: object | undefined, b: object | undefined): boolean {
  return a !== undefined && b !== undefined && JSON.stringify(a) === JSON.stringify(b);
}

function sameTarget(a: DocTarget | undefined, b: DocTarget | undefined): boolean {
  return a !== undefined && b !== undefined && a.database === b.database && a.collection === b.collection;
}

/** Whether `t` (of the same kind and connection) shows what `tab` would. */
function sameContent(t: Tab, tab: NewTab): boolean {
  switch (tab.kind) {
    case "table":
      return sameRef(t.table, tab.table);
    case "ddl":
      return sameRef(t.object, tab.object);
    case "redis":
      return t.redisDb === tab.redisDb;
    case "mongo_collection":
      return sameTarget(t.target, tab.target);
    case "sql":
    case "mongo_query":
      // Editors: every one is a new tab.
      return false;
  }
}

/**
 * The open tab showing the same thing as `tab`, if any: one per table,
 * object, Redis database (per connection) and Mongo collection. Editor tabs
 * (`sql`, `mongo_query`) are never reused.
 */
function existing(tabs: Tab[], tab: NewTab): Tab | undefined {
  return tabs.find((t) => t.kind === tab.kind && t.connId === tab.connId && sameContent(t, tab));
}

/**
 * Keeps `id` and the tabs on one side of it ("left": `id` and those before it;
 * "right": `id` and those after it). If the active tab is closed, `id` becomes
 * active.
 */
function keepRange(s: TabsState, id: string, side: "left" | "right"): Partial<TabsState> {
  const index = s.tabs.findIndex((t) => t.id === id);
  if (index < 0) return {};
  const tabs = side === "left" ? s.tabs.slice(0, index + 1) : s.tabs.slice(index);
  const activeKept = tabs.some((t) => t.id === s.activeId);
  return { tabs, activeId: activeKept ? s.activeId : id };
}

export const useTabs = create<TabsState>((set, get) => ({
  tabs: [],
  activeId: null,
  profileId: null,
  open: (tab) => {
    const found = existing(get().tabs, tab);
    if (found) {
      set({ activeId: found.id });
      return found.id;
    }
    const id = tab.id ?? crypto.randomUUID();
    set((s) => ({ tabs: [...s.tabs, { ...tab, id }], activeId: id }));
    return id;
  },
  close: (id) =>
    set((s) => {
      const index = s.tabs.findIndex((t) => t.id === id);
      if (index < 0) return {};
      const tabs = s.tabs.filter((t) => t.id !== id);
      if (s.activeId !== id) return { tabs };
      const next = tabs[index] ?? tabs[index - 1] ?? null;
      return { tabs, activeId: next?.id ?? null };
    }),
  closeOthers: (id) =>
    set((s) => {
      const keep = s.tabs.find((t) => t.id === id);
      return keep ? { tabs: [keep], activeId: id } : {};
    }),
  closeToRight: (id) => set((s) => keepRange(s, id, "left")),
  closeToLeft: (id) => set((s) => keepRange(s, id, "right")),
  closeAll: () => set({ tabs: [], activeId: null }),
  move: (id, toIndex) =>
    set((s) => {
      const from = s.tabs.findIndex((t) => t.id === id);
      if (from < 0) return {};
      const to = Math.max(0, Math.min(toIndex, s.tabs.length - 1));
      if (to === from) return {};
      const tabs = [...s.tabs];
      const [tab] = tabs.splice(from, 1);
      if (!tab) return {};
      tabs.splice(to, 0, tab);
      return { tabs };
    }),
  activate: (id) => set((s) => (s.tabs.some((t) => t.id === id) ? { activeId: id } : {})),
  update: (id, patch) => set((s) => ({ tabs: s.tabs.map((t) => (t.id === id ? patched(t, patch) : t)) })),
  updateMongoState: (id, patch) =>
    set((s) => ({
      tabs: s.tabs.map((t) => {
        if (t.id !== id) return t;
        // A Mongo tab made without a state starts from the defaults on its target.
        const base = t.mongoState ?? (t.target ? defaultTabState(t.target) : null);
        return base ? patched(t, { mongoState: { ...base, ...patch } }) : t;
      }),
    })),
  restore: (profileId, tabs) => set({ profileId, tabs, activeId: tabs[0]?.id ?? null }),
}));
