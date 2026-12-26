import { useQueryClient } from "@tanstack/react-query";
import { ChevronDown, ChevronRight, Folder, Lock, Search } from "lucide-react";
import { type DragEvent, type KeyboardEvent, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import { Input } from "@/components/ui/input";
import type { ConnectionView_Serialize, Group_Serialize, Paradigm } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { fold } from "@/lib/fold";
import { handleShortcuts, matches } from "@/lib/shortcuts";
import { useDebounced } from "@/lib/useDebounced";
import { cn } from "@/lib/utils";
import { useAppInfo } from "@/app/queries";
import { openQueryTab } from "@/app/tabActions";
import { MongoTree } from "@/features/explorer/MongoTree";
import { RedisTree } from "@/features/explorer/RedisTree";
import { useExplorerUi } from "@/features/explorer/explorerStore";
import { FilteredObjectTree, ObjectTree } from "@/features/explorer/ObjectTree";
import { DriverBadge, ObjectKindIcon } from "@/features/explorer/objectKindIcon";
import { SchemaDialogs } from "@/features/explorer/dialogs/SchemaDialogs";
import { explorerKeys, useDatabases } from "@/features/explorer/queries";
import { supportsDdl, useSchemaDialogs } from "@/features/explorer/schemaActions";
import { type ConnectionHits, useExplorerSearch } from "@/features/explorer/search";
import { useProfileUi } from "@/features/profile/profileStore";
import { useProfiles } from "@/features/profile/queries";
import { ConnectionSavedQueries, SavedQueryDialogs, UnboundSavedQueries } from "@/features/saved-queries/SavedQueriesPanel";
import { EnvBadge } from "@/features/safety/EnvBadge";
import { envStyles } from "@/features/safety/envStyles";
import { useConnectionsUi } from "./connectionsStore";
import { paradigmOf } from "./formModel";
import {
  useCloseConnection,
  useConnections,
  useDuplicateConnection,
  useGroups,
  useOpenConnection,
  useSaveConnection,
} from "./queries";
import { type LinkState, useSessions } from "./sessionStore";
import { buildTree, type TreeNode } from "./tree";

/** Drag payload type: the id of the dragged connection. */
const DRAG_TYPE = "application/x-navichicken-connection";

/** Filter matches in open connections' objects, by connection id. */
type ObjectHits = Map<string, ConnectionHits>;

/** How long the filter waits for typing to pause before it is applied. */
const FILTER_DEBOUNCE_MS = 200;

/**
 * Left panel: connections of the open profile, in nested groups, with a
 * quick filter over group and connection names and, in open connections,
 * database, schema and object names (ignoring case and diacritics).
 */
export function ConnectionTree() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { data: profiles } = useProfiles();
  const openError = useProfileUi((s) => s.openError);
  const showProfile = useProfileUi((s) => s.show);
  const filter = useConnectionsUi((s) => s.filter);
  const setFilter = useConnectionsUi((s) => s.setFilter);
  const openForm = useConnectionsUi((s) => s.openForm);
  const show = useConnectionsUi((s) => s.show);
  const connections = useConnections();
  const groups = useGroups();
  const save = useSaveConnection();
  const duplicate = useDuplicateConnection();
  const active = profiles?.active ?? null;

  const applied = useDebounced(filter, FILTER_DEBOUNCE_MS).trim();
  const filtering = applied !== "";
  const hits = useExplorerSearch(fold(applied));
  const nodes = useMemo(
    () => buildTree(groups.data ?? [], connections.data ?? [], applied, (id) => hits.has(id)),
    [groups.data, connections.data, applied, hits],
  );

  /** Moves a connection to `groupId` (`null` = root); secrets are kept as they are. */
  const move = (connectionId: string, groupId: string | null) => {
    const view = connections.data?.find((c) => c.config.id === connectionId);
    if (!view || view.config.group_id === groupId) return;
    save.mutate({ config: { ...view.config, group_id: groupId }, secrets: {} });
  };

  const actions: RowActions = { move, duplicate: (id) => duplicate.mutate(id) };
  const loadError = connections.error ?? groups.error ?? save.error ?? duplicate.error;

  return (
    <nav aria-label={t("tree.title")} className="flex h-full flex-col gap-2 bg-sidebar p-2">
      <div className="relative">
        <Search className="pointer-events-none absolute top-1/2 left-2 size-4 -translate-y-1/2 text-muted-foreground" />
        <Input
          className="h-8 pl-8"
          placeholder={t("tree.filter_placeholder")}
          aria-label={t("tree.filter_placeholder")}
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          disabled={!active}
        />
      </div>
      {openError || loadError ? (
        <p role="alert" className="px-1 text-sm text-destructive">
          {errorText(openError ?? loadError)}
        </p>
      ) : null}
      {!active ? (
        <div className="grid gap-2 px-1 text-muted-foreground">
          <p>{profiles?.profiles.length ? t("tree.no_profile_open") : t("tree.no_profile")}</p>
          <Button size="sm" variant="outline" className="justify-self-start" onClick={() => showProfile({ kind: "create" })}>
            {t("profile.menu.create")}
          </Button>
        </div>
      ) : (
        <ContextMenu>
          <ContextMenuTrigger asChild>
            <div
              role="tree"
              aria-label={t("tree.title")}
              className="min-h-0 flex-1 overflow-auto"
              onDragOver={(e) => acceptDrag(e)}
              onDrop={(e) => {
                const id = droppedId(e);
                if (id) move(id, null);
              }}
            >
              {nodes.map((n) => (
                <TreeRow key={n.id} node={n} depth={0} filtering={filtering} hits={hits} actions={actions} />
              ))}
              <UnboundSavedQueries />
              {nodes.length === 0 && connections.data ? (
                <p className="px-1 text-muted-foreground">{filtering ? t("tree.no_match") : t("tree.empty")}</p>
              ) : null}
            </div>
          </ContextMenuTrigger>
          <ContextMenuContent>
            <ContextMenuItem onSelect={() => openForm({ mode: "new", groupId: null })}>
              {t("tree.menu.new_connection")}
            </ContextMenuItem>
            <ContextMenuItem onSelect={() => show({ kind: "new-group", parentId: null })}>
              {t("tree.menu.new_group")}
            </ContextMenuItem>
          </ContextMenuContent>
        </ContextMenu>
      )}
      <SavedQueryDialogs />
      <SchemaDialogs />
    </nav>
  );
}

function acceptDrag(e: DragEvent): boolean {
  if (!e.dataTransfer.types.includes(DRAG_TYPE)) return false;
  e.preventDefault();
  e.dataTransfer.dropEffect = "move";
  return true;
}

function droppedId(e: DragEvent): string | null {
  const id = e.dataTransfer.getData(DRAG_TYPE);
  if (!id) return null;
  e.preventDefault();
  e.stopPropagation();
  return id;
}

interface RowActions {
  /** Moves a connection into a group (`null` = root). */
  move: (connectionId: string, groupId: string | null) => void;
  duplicate: (connectionId: string) => void;
}

function TreeRow(props: { node: TreeNode; depth: number; filtering: boolean; hits: ObjectHits; actions: RowActions }) {
  return props.node.kind === "group" ? (
    <GroupRow {...props} group={props.node.group} nodes={props.node.children} />
  ) : (
    <ConnectionRow
      connection={props.node.connection}
      depth={props.depth}
      actions={props.actions}
      hits={props.filtering ? props.hits.get(props.node.id) : undefined}
    />
  );
}

const rowClass =
  "flex w-full cursor-default items-center gap-1.5 rounded-sm py-1 pr-1 text-sm outline-none select-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring";

function GroupRow(props: {
  group: Group_Serialize;
  nodes: TreeNode[];
  depth: number;
  filtering: boolean;
  hits: ObjectHits;
  actions: RowActions;
}) {
  const { t } = useTranslation();
  const { group, nodes, depth } = props;
  const collapsed = useConnectionsUi((s) => s.collapsed[group.id] === true);
  const toggle = useConnectionsUi((s) => s.toggle);
  const openForm = useConnectionsUi((s) => s.openForm);
  const show = useConnectionsUi((s) => s.show);
  const [dropping, setDropping] = useState(false);
  const expanded = props.filtering || !collapsed;
  const Chevron = expanded ? ChevronDown : ChevronRight;

  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      toggle(group.id);
    }
  };

  return (
    <div role="treeitem" aria-expanded={expanded} aria-level={depth + 1} aria-selected={false}>
      <ContextMenu>
        <ContextMenuTrigger asChild>
          <div
            tabIndex={0}
            className={cn(rowClass, "font-medium", dropping && "bg-accent ring-1 ring-ring")}
            style={{ paddingLeft: `${depth * 12 + 4}px` }}
            onClick={() => toggle(group.id)}
            onKeyDown={onKeyDown}
            onDragOver={(e) => {
              if (acceptDrag(e)) setDropping(true);
            }}
            onDragLeave={() => setDropping(false)}
            onDrop={(e) => {
              setDropping(false);
              const id = droppedId(e);
              if (id) props.actions.move(id, group.id);
            }}
          >
            <Chevron className="size-4 shrink-0 text-muted-foreground" />
            <Folder className="size-4 shrink-0 text-muted-foreground" />
            <span className="truncate">{group.name}</span>
          </div>
        </ContextMenuTrigger>
        <ContextMenuContent>
          <ContextMenuItem onSelect={() => openForm({ mode: "new", groupId: group.id })}>
            {t("tree.menu.new_connection")}
          </ContextMenuItem>
          <ContextMenuItem onSelect={() => show({ kind: "new-group", parentId: group.id })}>
            {t("tree.menu.new_subgroup")}
          </ContextMenuItem>
          <ContextMenuSeparator />
          <ContextMenuItem onSelect={() => show({ kind: "rename-group", group })}>{t("tree.menu.rename")}</ContextMenuItem>
          <ContextMenuItem variant="destructive" onSelect={() => show({ kind: "delete-group", group })}>
            {t("tree.menu.delete")}
          </ContextMenuItem>
        </ContextMenuContent>
      </ContextMenu>
      {expanded && nodes.length > 0 ? (
        <div role="group">
          {nodes.map((n) => (
            <TreeRow key={n.id} node={n} depth={depth + 1} filtering={props.filtering} hits={props.hits} actions={props.actions} />
          ))}
        </div>
      ) : null}
    </div>
  );
}

/** The objects tree of an open connection, by its driver's paradigm. */
function ConnectionObjects(props: { connection: ConnectionView_Serialize; paradigm: Paradigm; depth: number }) {
  switch (props.paradigm) {
    case "key_value":
      return <RedisTree connection={props.connection} depth={props.depth} />;
    case "document":
      return <MongoTree connection={props.connection} depth={props.depth} />;
    case "sql":
      return <ObjectTree connection={props.connection} depth={props.depth} />;
  }
}

function ConnectionRow({
  connection,
  depth,
  actions,
  hits,
}: {
  connection: ConnectionView_Serialize;
  depth: number;
  actions: RowActions;
  /** While filtering: what matched in its objects (shown expanded, in place of its tree). */
  hits?: ConnectionHits;
}) {
  const { t } = useTranslation();
  const openForm = useConnectionsUi((s) => s.openForm);
  const show = useConnectionsUi((s) => s.show);
  const { config } = connection;
  const env = envStyles(config.environment);
  const edit = () => openForm({ mode: "edit", connection });
  const link = useSessions((s) => s.open[config.id]?.link);
  const opening = useSessions((s) => s.opening[config.id] === true);
  const openConnection = useOpenConnection();
  const closeConnection = useCloseConnection();
  const queryClient = useQueryClient();
  // An open connection expands into its objects; matches inside it are always shown.
  const expanded = (useExplorerUi((s) => s.expanded[config.id] === true) || hits !== undefined) && link !== undefined;
  const toggleObjects = useExplorerUi((s) => s.toggle);
  const drivers = useAppInfo().data?.drivers;
  const paradigm = paradigmOf(config.kind, drivers);
  const sql = paradigm === "sql";
  // The database nodes listed under it (their saved queries are shown there).
  const databases = useDatabases(config.id, sql && expanded && hits === undefined);
  const shownDatabases = sql && expanded && hits === undefined ? (databases.data ?? null) : null;
  const Chevron = expanded ? ChevronDown : ChevronRight;
  /**
   * Double-click / Enter: what "Open" does. A connection that is up just
   * shows its objects; a closed one, or one whose tunnel is down, is
   * (re)opened (opening expands it). Editing is in the context menu.
   */
  const activate = () => {
    if (link === "connected" || link === "reconnecting") {
      if (!expanded) toggleObjects(config.id);
      return;
    }
    if (!opening) openConnection.mutate(connection);
  };

  return (
    <>
      <ContextMenu>
        <ContextMenuTrigger asChild>
          <div
            role="treeitem"
            aria-level={depth + 1}
            aria-selected={false}
            tabIndex={0}
            draggable
            className={rowClass}
            aria-expanded={link ? expanded : undefined}
            style={{ paddingLeft: `${depth * 12 + 4}px` }}
            onDoubleClick={activate}
            onKeyDown={(e) => {
              // F5 / ⌘/Ctrl+R: the connection's objects are read again.
              if (
                handleShortcuts(e, {
                  "tree.refresh": link
                    ? () => void queryClient.invalidateQueries({ queryKey: explorerKeys.connection(config.id) })
                    : undefined,
                })
              ) {
                return;
              }
              if (matches("tree.open", e)) {
                e.preventDefault();
                activate();
              } else if (link && (e.key === "ArrowRight" || e.key === "ArrowLeft") && expanded !== (e.key === "ArrowRight")) {
                e.preventDefault();
                toggleObjects(config.id);
              }
            }}
            onDragStart={(e) => {
              e.dataTransfer.setData(DRAG_TYPE, config.id);
              e.dataTransfer.effectAllowed = "move";
            }}
            // Dropping onto a connection means "into the same group as this one".
            onDragOver={(e) => acceptDrag(e)}
            onDrop={(e) => {
              const id = droppedId(e);
              if (id) actions.move(id, config.group_id);
            }}
          >
            {link ? (
              <button
                type="button"
                tabIndex={-1}
                aria-label={expanded ? t("explorer.collapse") : t("explorer.expand")}
                className="flex size-4 shrink-0 items-center justify-center rounded-sm text-muted-foreground hover:text-foreground"
                onClick={(e) => {
                  e.stopPropagation();
                  toggleObjects(config.id);
                }}
                onDoubleClick={(e) => e.stopPropagation()}
              >
                <Chevron className="size-4" />
              </button>
            ) : (
              <span className="size-4 shrink-0" aria-hidden />
            )}
            <ObjectKindIcon kind="Database" />
            <DriverBadge kind={config.kind} label={t(`tree.driver_short.${config.kind}`)} />
            <span className={cn("truncate border-l-2 pl-1", env.border)}>{config.name}</span>
            <LinkDot link={link} opening={opening} />
            {config.read_only ? (
              <Lock className="size-3 shrink-0 text-muted-foreground" aria-label={t("tree.read_only")} />
            ) : null}
            <EnvBadge environment={config.environment} className="ml-auto" />
          </div>
        </ContextMenuTrigger>
        <ContextMenuContent>
          {link === "down" ? (
            // The tunnel gave up: opening again replaces the dead connection.
            <ContextMenuItem disabled={opening} onSelect={() => openConnection.mutate(connection)}>
              {t("tree.menu.reopen")}
            </ContextMenuItem>
          ) : null}
          {link ? (
            <ContextMenuItem onSelect={() => closeConnection.mutate(config.id)}>{t("tree.menu.close")}</ContextMenuItem>
          ) : (
            <ContextMenuItem disabled={opening} onSelect={() => openConnection.mutate(connection)}>
              {t("tree.menu.open")}
            </ContextMenuItem>
          )}
          {link && sql ? (
            <ContextMenuItem onSelect={() => openQueryTab(t, config.id, config.default_database)}>
              {t("explorer.menu.new_query")}
            </ContextMenuItem>
          ) : null}
          {link && sql && supportsDdl(config.kind, drivers) ? (
            <ContextMenuItem onSelect={() => useSchemaDialogs.getState().show({ kind: "create_database", connection })}>
              {t("explorer.menu.new_database")}
            </ContextMenuItem>
          ) : null}
          <ContextMenuItem onSelect={edit}>{t("tree.menu.edit")}</ContextMenuItem>
          <ContextMenuItem onSelect={() => actions.duplicate(config.id)}>{t("tree.menu.duplicate")}</ContextMenuItem>
          <ContextMenuItem variant="destructive" onSelect={() => show({ kind: "delete-connection", connection })}>
            {t("tree.menu.delete")}
          </ContextMenuItem>
          <ContextMenuSeparator />
          <ContextMenuItem onSelect={() => show({ kind: "new-group", parentId: config.group_id })}>
            {t("tree.menu.new_group")}
          </ContextMenuItem>
        </ContextMenuContent>
      </ContextMenu>
      {expanded ? (
        hits && sql ? (
          <FilteredObjectTree connection={connection} hits={hits} depth={depth + 1} />
        ) : (
          <ConnectionObjects connection={connection} paradigm={paradigm} depth={depth + 1} />
        )
      ) : null}
      <ConnectionSavedQueries connId={config.id} depth={depth + 1} shownDatabases={shownDatabases} />
    </>
  );
}

const LINK_DOT: Record<LinkState, { className: string; label: string }> = {
  connected: { className: "bg-green-500", label: "tree.connected" },
  reconnecting: { className: "bg-amber-500", label: "status.reconnecting" },
  down: { className: "bg-destructive", label: "status.down" },
};

/** Whether the connection is open (green), reconnecting (amber), down (red) or opening. */
function LinkDot({ link, opening }: { link: LinkState | undefined; opening: boolean }) {
  const { t } = useTranslation();
  if (opening) {
    return (
      <span
        className="size-2 shrink-0 animate-pulse rounded-full bg-muted-foreground"
        role="img"
        aria-label={t("tree.connecting")}
      />
    );
  }
  if (!link) return null;
  const dot = LINK_DOT[link];
  return <span className={cn("size-2 shrink-0 rounded-full", dot.className)} role="img" aria-label={t(dot.label)} />;
}
