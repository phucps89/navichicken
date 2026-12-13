import { create } from "zustand";
import type { ObjectRef_Serialize, TableRef_Serialize } from "@/ipc/bindings";

export type TabKind = "sql" | "table" | "ddl";

/** One tab of the workspace. Only `sql` tabs are autosaved and restored. */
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
}

export type NewTab = Omit<Tab, "id"> & { id?: string };

interface TabsState {
  tabs: Tab[];
  activeId: string | null;
  /** The profile these tabs belong to (`null` before they are restored). */
  profileId: string | null;
  /** Opens a tab and activates it; a table or object already open is activated instead. Returns its id. */
  open: (tab: NewTab) => string;
  close: (id: string) => void;
  activate: (id: string) => void;
  update: (id: string, patch: Partial<Omit<Tab, "id" | "kind">>) => void;
  /** Replaces every tab (start-up, profile switch). */
  restore: (profileId: string | null, tabs: Tab[]) => void;
}

function sameRef(a: object | undefined, b: object | undefined): boolean {
  return a !== undefined && b !== undefined && JSON.stringify(a) === JSON.stringify(b);
}

/** The open tab showing the same table / object as `tab`, if any. */
function existing(tabs: Tab[], tab: NewTab): Tab | undefined {
  if (tab.kind === "sql") return undefined;
  return tabs.find(
    (t) =>
      t.kind === tab.kind &&
      t.connId === tab.connId &&
      (tab.kind === "table" ? sameRef(t.table, tab.table) : sameRef(t.object, tab.object)),
  );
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
  activate: (id) => set((s) => (s.tabs.some((t) => t.id === id) ? { activeId: id } : {})),
  update: (id, patch) => set((s) => ({ tabs: s.tabs.map((t) => (t.id === id ? { ...t, ...patch } : t)) })),
  restore: (profileId, tabs) => set({ profileId, tabs, activeId: tabs[0]?.id ?? null }),
}));
