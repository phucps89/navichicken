import { createContext, useContext, useEffect, useId } from "react";
import { create } from "zustand";
import type { Tab } from "./tabsStore";

/**
 * What closing a tab would lose that the tab store does not hold, as the
 * tab's views report it: an open manual transaction (rolled back with the
 * session), grid edits not applied yet.
 */
export interface TabGuardFlags {
  inTransaction?: boolean;
  pendingEdits?: boolean;
}

/** Each tab's flags, by the view (`source`) that reports them. */
export type TabGuards = Record<string, Record<string, TabGuardFlags>>;

interface TabGuardsState {
  guards: TabGuards;
  /** Sets (or with `null`, removes) what view `source` of tab `tabId` reports. */
  publish: (tabId: string, source: string, flags: TabGuardFlags | null) => void;
}

export const useTabGuards = create<TabGuardsState>((set) => ({
  guards: {},
  publish: (tabId, source, flags) =>
    set((s) => {
      const tab = { ...s.guards[tabId] };
      if (flags) tab[source] = flags;
      else delete tab[source];
      const guards = { ...s.guards, [tabId]: tab };
      if (Object.keys(tab).length === 0) delete guards[tabId];
      return { guards };
    }),
}));

/** The tab a view is drawn in (set by the tab host around each tab's content). */
export const TabIdContext = createContext<string | null>(null);

/**
 * Reports `flags` for the tab this view is drawn in, kept up to date, and
 * withdrawn when the view goes away. Outside a tab it does nothing.
 */
export function useTabGuard(flags: TabGuardFlags): void {
  const tabId = useContext(TabIdContext);
  const source = useId();
  const { inTransaction = false, pendingEdits = false } = flags;
  useEffect(() => {
    if (!tabId) return;
    useTabGuards.getState().publish(tabId, source, { inTransaction, pendingEdits });
  }, [tabId, source, inTransaction, pendingEdits]);
  useEffect(() => {
    if (!tabId) return;
    return () => useTabGuards.getState().publish(tabId, source, null);
  }, [tabId, source]);
}

/** Text typed in a tab that closing it would throw away: SQL editor text, a Mongo query or pipeline, a draft. */
function hasText(tab: Tab): boolean {
  if (tab.kind === "sql") return (tab.content ?? "").trim() !== "";
  const d = tab.design;
  if (d) return d.isNew || d.convertCharset !== null || JSON.stringify(d.draft) !== JSON.stringify(d.original);
  // shortcut: an edit tab does not keep the server's text, so an untouched one asks too.
  if (tab.objectEdit) return tab.objectEdit.edit.text.trim() !== "" || !!tab.objectEdit.recovery;
  const m = tab.mongoState;
  if (!m) return false;
  return [m.filter, m.projection, m.sort].some((text) => text.trim() !== "") || m.pipeline.replace(/\s/g, "") !== "[]";
}

/**
 * The tabs of `tabs` that closing would lose work in: text not run or saved
 * elsewhere ([`hasText`]), an open transaction or pending grid edits
 * (reported in `guards`).
 */
export function tabsWithUnsavedWork(tabs: Tab[], guards: TabGuards): Tab[] {
  return tabs.filter(
    (tab) => hasText(tab) || Object.values(guards[tab.id] ?? {}).some((f) => f.inTransaction === true || f.pendingEdits === true),
  );
}
