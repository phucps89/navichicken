import type { TFunction } from "i18next";
import { useMemo } from "react";
import { paradigmOf } from "@/features/connections/formModel";
import { useConnections } from "@/features/connections/queries";
import { useSessions } from "@/features/connections/sessionStore";
import type { ConnectionView_Serialize, DocTarget, DriverInfoView } from "@/ipc/bindings";
import { useAppInfo } from "./queries";
import { openMongoQueryTab, openQueryTab, openRedisTab } from "./tabActions";
import { type Tab, useTabs } from "./tabsStore";

/** What "New query" (toolbar, ⌘T) opens, by the paradigm of the connection it picks. */
export type NewQueryTarget =
  | { kind: "sql"; connId: string; database: string | null }
  | { kind: "redis"; connId: string; db: number }
  | { kind: "mongo"; connId: string; target: DocTarget };

interface NewQueryInput {
  tabs: Tab[];
  activeId: string | null;
  /** Open connections, in the order they were opened. */
  open: Record<string, unknown>;
  /** The connection opened last. */
  lastOpened: string | null;
  connections: ConnectionView_Serialize[] | undefined;
  drivers: DriverInfoView[] | undefined;
}

/**
 * What "New query" opens. The connection is the active tab's (when open),
 * else the one opened last; by its paradigm:
 * - SQL: a SQL tab, on the active tab's database or the connection's default;
 * - Redis: its Redis tab (the active Redis tab's database, else db0);
 * - MongoDB: a find query on the active Mongo tab's collection. Without one
 *   (no collection to query), an open SQL connection is used instead.
 * `null` when there is nothing it can open a query on. A SQL tab is never
 * opened on a non-SQL connection.
 */
export function newQueryTarget({ tabs, activeId, open, lastOpened, connections, drivers }: NewQueryInput): NewQueryTarget | null {
  const tab = tabs.find((t) => t.id === activeId);
  const connectionOf = (id: string) => (id in open ? connections?.find((c) => c.config.id === id) : undefined);
  const sqlTarget = (c: ConnectionView_Serialize): NewQueryTarget => ({
    kind: "sql",
    connId: c.config.id,
    database: tab?.connId === c.config.id && tab.database ? tab.database : c.config.default_database,
  });

  const primaryId = tab?.connId && tab.connId in open ? tab.connId : lastOpened;
  const primary = primaryId ? connectionOf(primaryId) : undefined;
  if (primary) {
    const onPrimary = tab?.connId === primary.config.id ? tab : undefined;
    switch (paradigmOf(primary.config.kind, drivers)) {
      case "sql":
        return sqlTarget(primary);
      case "key_value":
        return { kind: "redis", connId: primary.config.id, db: onPrimary?.kind === "redis" ? (onPrimary.redisDb ?? 0) : 0 };
      case "document": {
        const mongoTab = onPrimary?.kind === "mongo_collection" || onPrimary?.kind === "mongo_query" ? onPrimary : undefined;
        const target = mongoTab?.mongoState?.target ?? mongoTab?.target;
        if (target) return { kind: "mongo", connId: primary.config.id, target };
        break;
      }
    }
  }

  // An open SQL connection: the one opened last first.
  const candidates = [...(lastOpened ? [lastOpened] : []), ...Object.keys(open).reverse()];
  for (const id of candidates) {
    const c = connectionOf(id);
    if (c && paradigmOf(c.config.kind, drivers) === "sql") return sqlTarget(c);
  }
  return null;
}

/** Opens what `target` says; returns the tab's id. */
export function openNewQuery(t: TFunction, target: NewQueryTarget): string {
  switch (target.kind) {
    case "sql":
      return openQueryTab(t, target.connId, target.database);
    case "redis":
      return openRedisTab(t, target.connId, target.db);
    case "mongo":
      return openMongoQueryTab(t, target.connId, target.target);
  }
}

/** [`newQueryTarget`] from the stores' current state (for key handlers). */
export function currentNewQueryTarget(
  connections: ConnectionView_Serialize[] | undefined,
  drivers: DriverInfoView[] | undefined,
): NewQueryTarget | null {
  const { tabs, activeId } = useTabs.getState();
  const { open, active } = useSessions.getState();
  return newQueryTarget({ tabs, activeId, open, lastOpened: active, connections, drivers });
}

/** [`newQueryTarget`], kept up to date (for the toolbar button). */
export function useNewQueryTarget(): NewQueryTarget | null {
  const tabs = useTabs((s) => s.tabs);
  const activeId = useTabs((s) => s.activeId);
  const open = useSessions((s) => s.open);
  const lastOpened = useSessions((s) => s.active);
  const connections = useConnections().data;
  const drivers = useAppInfo().data?.drivers;
  return useMemo(
    () => newQueryTarget({ tabs, activeId, open, lastOpened, connections, drivers }),
    [tabs, activeId, open, lastOpened, connections, drivers],
  );
}
