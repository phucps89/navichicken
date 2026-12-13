import { ChevronDown, ChevronRight, FileCode, Unlink } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { openQueryTab } from "@/app/tabActions";
import { useTabs } from "@/app/tabsStore";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { NameDialog } from "@/components/NameDialog";
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuTrigger } from "@/components/ui/context-menu";
import { useConnections } from "@/features/connections/queries";
import { useSessions } from "@/features/connections/sessionStore";
import type { SavedQuery_Serialize } from "@/ipc/bindings";
import { useDeleteSavedQuery, useSavedQueries, useSaveQuery } from "./queries";
import { useSavedQueriesUi } from "./savedQueriesStore";

const rowClass =
  "flex w-full cursor-default items-center gap-1.5 rounded-sm py-1 pr-1 text-sm outline-none select-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring";

/**
 * The "Saved queries" folder under a connection (only shown when it has
 * any): its queries bound to no database, and those whose database is not
 * shown in the tree right now (`shownDatabases`: the database nodes listed
 * under the connection, `null` while it is closed or collapsed), so every
 * query stays reachable. The others are under their database's node.
 */
export function ConnectionSavedQueries({
  connId,
  depth,
  shownDatabases = null,
}: {
  connId: string;
  depth: number;
  shownDatabases?: readonly string[] | null;
}) {
  const { t } = useTranslation();
  const queries = (useSavedQueries().data ?? []).filter(
    (q) => q.connection_id === connId && (q.database === null || !shownDatabases?.includes(q.database)),
  );
  return <QueryFolder label={t("saved.title")} icon="folder" queries={queries} depth={depth} showDatabase />;
}

/** The "Saved queries" folder under a database node: the connection's queries saved on that database. */
export function DatabaseSavedQueries({ connId, db, depth }: { connId: string; db: string; depth: number }) {
  const { t } = useTranslation();
  const queries = (useSavedQueries().data ?? []).filter((q) => q.connection_id === connId && q.database === db);
  return <QueryFolder label={t("saved.title")} icon="folder" queries={queries} depth={depth} />;
}

/** The "No connection" folder at the end of the tree: saved queries bound to no connection. */
export function UnboundSavedQueries() {
  const { t } = useTranslation();
  const queries = (useSavedQueries().data ?? []).filter((q) => q.connection_id === null);
  return <QueryFolder label={t("saved.unbound")} icon="unbound" queries={queries} depth={0} />;
}

function QueryFolder(props: {
  label: string;
  icon: "folder" | "unbound";
  queries: SavedQuery_Serialize[];
  depth: number;
  /** Rows also name their query's database (it is not their parent node). */
  showDatabase?: boolean;
}) {
  const [expanded, setExpanded] = useState(false);
  if (props.queries.length === 0) return null;
  const Chevron = expanded ? ChevronDown : ChevronRight;
  const Icon = props.icon === "unbound" ? Unlink : FileCode;
  return (
    <div role="treeitem" aria-expanded={expanded} aria-level={props.depth + 1} aria-selected={false}>
      <div
        tabIndex={0}
        className={rowClass}
        style={{ paddingLeft: `${props.depth * 12 + 4}px` }}
        onClick={() => setExpanded(!expanded)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            setExpanded(!expanded);
          }
        }}
      >
        <Chevron className="size-4 shrink-0 text-muted-foreground" />
        <Icon className="size-4 shrink-0 text-muted-foreground" />
        <span className="truncate">{props.label}</span>
        <span className="ml-auto text-xs text-muted-foreground">{props.queries.length}</span>
      </div>
      {expanded ? (
        <div role="group">
          {props.queries.map((q) => (
            <QueryRow key={q.id} query={q} depth={props.depth + 1} showDatabase={props.showDatabase} />
          ))}
        </div>
      ) : null}
    </div>
  );
}

/**
 * Opens a saved query in a new SQL tab (an already open tab of it is shown
 * instead) on its connection and database; a database that no longer exists
 * falls back to the connection's default (the editor says so). A query
 * without a connection opens on the active tab's connection, else the one
 * opened last, else the first connection.
 */
function useOpenSavedQuery() {
  const { t } = useTranslation();
  const connections = useConnections().data;
  return (q: SavedQuery_Serialize) => {
    const open = useTabs.getState().tabs.find((tab) => tab.kind === "sql" && tab.savedQueryId === q.id);
    if (open) {
      useTabs.getState().activate(open.id);
      return;
    }
    const { tabs, activeId } = useTabs.getState();
    const activeConn = tabs.find((tab) => tab.id === activeId)?.connId;
    const connId = q.connection_id ?? activeConn ?? useSessions.getState().active ?? connections?.[0]?.config.id;
    if (!connId) return;
    const database = q.database ?? connections?.find((c) => c.config.id === connId)?.config.default_database ?? null;
    openQueryTab(t, connId, database, q.sql, { id: q.id, name: q.name, verifyDatabase: q.database !== null });
  };
}

function QueryRow({ query, depth, showDatabase }: { query: SavedQuery_Serialize; depth: number; showDatabase?: boolean }) {
  const { t } = useTranslation();
  const open = useOpenSavedQuery();
  const show = useSavedQueriesUi((s) => s.show);
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <div
          role="treeitem"
          aria-level={depth + 1}
          aria-selected={false}
          tabIndex={0}
          className={rowClass}
          style={{ paddingLeft: `${depth * 12 + 4 + 20}px` }}
          title={query.sql.slice(0, 300)}
          onDoubleClick={() => open(query)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              open(query);
            }
          }}
        >
          <span className="truncate">{query.name}</span>
          {showDatabase && query.database ? (
            <span className="ml-auto truncate text-xs text-muted-foreground">{query.database}</span>
          ) : null}
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem onSelect={() => open(query)}>{t("saved.menu.open")}</ContextMenuItem>
        <ContextMenuItem onSelect={() => show({ kind: "rename", query })}>{t("saved.menu.rename")}</ContextMenuItem>
        <ContextMenuItem variant="destructive" onSelect={() => show({ kind: "delete", query })}>
          {t("saved.menu.delete")}
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}

/** Rename and delete dialogs of the saved queries tree. */
export function SavedQueryDialogs() {
  const { t } = useTranslation();
  const dialog = useSavedQueriesUi((s) => s.dialog);
  const show = useSavedQueriesUi((s) => s.show);
  const save = useSaveQuery();
  const remove = useDeleteSavedQuery();
  const close = (open: boolean) => {
    if (open) return;
    save.reset();
    remove.reset();
    show(null);
  };
  return (
    <>
      <NameDialog
        open={dialog?.kind === "rename"}
        title={t("saved.rename_title")}
        label={t("saved.name")}
        initial={dialog?.kind === "rename" ? dialog.query.name : ""}
        submitLabel={t("common.save")}
        pending={save.isPending}
        error={save.error}
        onSubmit={(raw) => {
          const name = raw.trim();
          if (dialog?.kind !== "rename" || !name) return;
          const { query } = dialog;
          save.mutate(
            { ...query, name, updated_at: new Date().toISOString() },
            {
              onSuccess: () => {
                // Tabs of this query follow its new name.
                for (const tab of useTabs.getState().tabs) {
                  if (tab.savedQueryId === query.id) useTabs.getState().update(tab.id, { title: name });
                }
                show(null);
              },
            },
          );
        }}
        onOpenChange={close}
      />
      <ConfirmDialog
        open={dialog?.kind === "delete"}
        title={t("saved.delete_title")}
        description={t("saved.delete_description", { name: dialog?.kind === "delete" ? dialog.query.name : "" })}
        confirmLabel={t("common.delete")}
        pending={remove.isPending}
        error={remove.error}
        onConfirm={() => dialog?.kind === "delete" && remove.mutate(dialog.query.id, { onSuccess: () => show(null) })}
        onOpenChange={close}
      />
    </>
  );
}
