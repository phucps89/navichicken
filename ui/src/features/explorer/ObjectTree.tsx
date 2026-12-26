import { useQueryClient } from "@tanstack/react-query";
import { ChevronDown, ChevronRight } from "lucide-react";
import { createContext, type KeyboardEvent, type ReactNode, useContext } from "react";
import { useTranslation } from "react-i18next";
import { useAppInfo } from "@/app/queries";
import { hasData, openDdlTab, openQueryTab, openTableTab } from "@/app/tabActions";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import type { ConnectionView_Serialize, ObjectKind, ObjectRef_Serialize } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { handleShortcuts, matches } from "@/lib/shortcuts";
import { useExplorerUi } from "./explorerStore";
import { ObjectKindIcon } from "./objectKindIcon";
import {
  designTable,
  dropDatabase,
  dropObject,
  editObject,
  newObject,
  newTable,
  supportsDdl,
  useSchemaDialogs,
} from "./schemaActions";
import { DatabaseSavedQueries } from "@/features/saved-queries/SavedQueriesPanel";
import { explorerKeys, useDatabases, useObjects, useSchemas } from "./queries";
import { type ConnectionHits, type DatabaseHit, MAX_DATABASES } from "./search";

const MYSQL_KINDS: ObjectKind[] = ["Table", "View", "Procedure", "Function", "Trigger"];
const PG_KINDS: ObjectKind[] = ["Table", "View", "Sequence", "Function", "Procedure", "Trigger"];
/** The kinds the object editor creates and edits. */
const EDITABLE_KINDS: ReadonlySet<ObjectKind> = new Set(["View", "Procedure", "Function", "Trigger"]);

/** An object group's kind and where its "New…" creates. */
interface Group {
  kind: ObjectKind;
  schema: string | null;
}

const rowClass =
  "flex w-full cursor-default items-center gap-1.5 rounded-sm py-0.5 pr-1 text-sm outline-none select-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring";

const indent = (depth: number) => ({ paddingLeft: `${depth * 12 + 4}px` });

/** The connection the menus change objects on; `null` when its driver has no `"ddl"`. */
const DdlConnection = createContext<ConnectionView_Serialize | null>(null);

function DdlProvider({ connection, children }: { connection: ConnectionView_Serialize; children: ReactNode }) {
  const drivers = useAppInfo().data?.drivers;
  return <DdlConnection.Provider value={supportsDdl(connection.config.kind, drivers) ? connection : null}>{children}</DdlConnection.Provider>;
}

/**
 * The objects of an open connection, loaded one level at a time as nodes
 * are expanded: databases → schemas (Postgres) → object kinds → objects.
 */
export function ObjectTree({ connection, depth }: { connection: ConnectionView_Serialize; depth: number }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const connId = connection.config.id;
  const databases = useDatabases(connId, true);
  return (
    <DdlProvider connection={connection}>
      <div role="group" aria-label={t("explorer.objects_of", { name: connection.config.name })}>
        <Status depth={depth} loading={databases.isPending} error={databases.error ? errorText(databases.error) : null} />
        {databases.data?.map((db) => (
          <DatabaseNode key={db} connection={connection} db={db} depth={depth} />
        ))}
        {databases.data?.length === 0 ? <Empty depth={depth} /> : null}
      </div>
    </DdlProvider>
  );
}

/**
 * The explorer filter's matches in an open connection: matching databases,
 * schemas and objects, with the nodes leading to them expanded (without
 * changing the user's own expansion, which is back once the filter is
 * cleared). A matching database or schema with nothing matching inside is
 * shown as usual.
 */
export function FilteredObjectTree(props: { connection: ConnectionView_Serialize; hits: ConnectionHits; depth: number }) {
  const { t } = useTranslation();
  const { connection, depth } = props;
  return (
    <DdlProvider connection={connection}>
      <div role="group" aria-label={t("explorer.objects_of", { name: connection.config.name })}>
        {props.hits.capped ? <Note depth={depth}>{t("explorer.filter_capped", { max: MAX_DATABASES })}</Note> : null}
        {props.hits.databases.map((hit) =>
          hit.objects.length === 0 ? (
            <DatabaseNode key={hit.db} connection={connection} db={hit.db} depth={depth} />
          ) : (
            <DatabaseNode key={hit.db} connection={connection} db={hit.db} depth={depth}>
              <FilteredObjects connId={connection.config.id} hit={hit} depth={depth + 1} />
            </DatabaseNode>
          ),
        )}
      </div>
    </DdlProvider>
  );
}

/** At most this many matches of a database are shown (the rest are counted). */
export const MAX_SHOWN_PER_DATABASE = 200;

function Note({ depth, children }: { depth: number; children: ReactNode }) {
  return (
    <p className="py-0.5 pr-1 text-xs text-muted-foreground" style={indent(depth + 1)}>
      {children}
    </p>
  );
}

function FilteredObjects({ connId, hit, depth }: { connId: string; hit: DatabaseHit; depth: number }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const { db } = hit;
  const refreshOf = (obj: ObjectRef_Serialize) => () =>
    void client.invalidateQueries({ queryKey: explorerKeys.objects(connId, { database: db, schema: obj.schema, kind: obj.kind }) });
  const shown = hit.objects.slice(0, MAX_SHOWN_PER_DATABASE);
  const more = hit.objects.length - shown.length;
  const objects = shown.filter((o) => o.kind !== "Schema");
  const schemas = [...new Set([...shown.map((o) => o.schema).filter((s): s is string => s !== null)])].sort((a, b) =>
    a.localeCompare(b),
  );
  const node = (obj: ObjectRef_Serialize, d: number) => (
    <ObjectNode key={`${obj.kind}/${obj.parent ?? ""}/${obj.name}/${obj.signature ?? ""}`} connId={connId} obj={obj} depth={d} onRefresh={refreshOf(obj)} />
  );
  return (
    <>
      {objects.filter((o) => o.schema === null).map((o) => node(o, depth))}
      {schemas.map((schema) => {
        const inside = objects.filter((o) => o.schema === schema);
        return inside.length === 0 ? (
          <SchemaNode key={schema} connId={connId} db={db} schema={schema} depth={depth} />
        ) : (
          <SchemaNode key={schema} connId={connId} db={db} schema={schema} depth={depth}>
            {inside.map((o) => node(o, depth + 1))}
          </SchemaNode>
        );
      })}
      {more > 0 ? <Note depth={depth - 1}>{t("explorer.filter_more", { count: more })}</Note> : null}
    </>
  );
}

/** "Loading…" or the error of a node's children, under the node at `depth`. */
export function Status({ depth, loading, error }: { depth: number; loading: boolean; error: string | null }) {
  const { t } = useTranslation();
  if (error) {
    return (
      <p role="alert" className="py-0.5 pr-1 text-xs text-destructive" style={indent(depth + 1)}>
        {error}
      </p>
    );
  }
  if (!loading) return null;
  return (
    <p className="py-0.5 text-xs text-muted-foreground" style={indent(depth + 1)}>
      {t("explorer.loading")}
    </p>
  );
}

/** "Nothing here." under the node at `depth`. */
export function Empty({ depth }: { depth: number }) {
  const { t } = useTranslation();
  return (
    <p className="py-0.5 text-xs text-muted-foreground" style={indent(depth + 1)}>
      {t("explorer.empty")}
    </p>
  );
}

/**
 * One expandable row with its context menu, and its children when expanded.
 * Shared by the SQL, Redis and MongoDB trees.
 */
export function Node(props: {
  nodeKey: string;
  depth: number;
  /** The kind whose icon the row shows (`objectKindIcon`), unless `icon` is given. */
  kind?: ObjectKind;
  icon?: ReactNode;
  label: ReactNode;
  title?: string;
  menu: ReactNode;
  children?: ReactNode;
  /** Leaf nodes cannot expand. */
  leaf?: boolean;
  /** Double-click / Enter (an expandable node without it toggles on Enter). */
  onOpen?: () => void;
  /** F5 / ⌘/Ctrl+R: reads the node's children again. */
  onRefresh?: () => void;
  /** Shown expanded whatever the user's expansion (filter results); that expansion is kept. */
  forceExpanded?: boolean;
}) {
  const expanded = useExplorerUi((s) => s.expanded[props.nodeKey] === true) || props.forceExpanded === true;
  const toggle = useExplorerUi((s) => s.toggle);
  const Chevron = expanded ? ChevronDown : ChevronRight;
  const activate = () => (props.onOpen ? props.onOpen() : props.leaf ? undefined : toggle(props.nodeKey));
  const onKeyDown = (e: KeyboardEvent) => {
    if (handleShortcuts(e, { "tree.refresh": props.onRefresh })) return;
    if (matches("tree.open", e)) {
      e.preventDefault();
      activate();
    } else if (!props.leaf && e.key === " ") {
      e.preventDefault();
      toggle(props.nodeKey);
    } else if (!props.leaf && e.key === "ArrowRight" && !expanded) {
      toggle(props.nodeKey);
    } else if (!props.leaf && e.key === "ArrowLeft" && expanded) {
      toggle(props.nodeKey);
    }
  };
  return (
    <div role="none">
      <ContextMenu>
        <ContextMenuTrigger asChild>
          <div
            role="treeitem"
            aria-level={props.depth + 1}
            aria-expanded={props.leaf ? undefined : expanded}
            aria-selected={false}
            tabIndex={0}
            title={props.title}
            className={rowClass}
            style={indent(props.depth)}
            onClick={props.leaf ? undefined : () => toggle(props.nodeKey)}
            onDoubleClick={props.onOpen}
            onKeyDown={onKeyDown}
          >
            {props.leaf ? (
              <span className="size-4 shrink-0" aria-hidden />
            ) : (
              <Chevron className="size-4 shrink-0 text-muted-foreground" aria-hidden />
            )}
            {props.icon ?? (props.kind ? <ObjectKindIcon kind={props.kind} /> : null)}
            <span className="truncate">{props.label}</span>
          </div>
        </ContextMenuTrigger>
        <ContextMenuContent>{props.menu}</ContextMenuContent>
      </ContextMenu>
      {expanded && !props.leaf ? <div role="group">{props.children}</div> : null}
    </div>
  );
}

function copy(text: string) {
  void navigator.clipboard?.writeText(text).catch(() => undefined);
}

/** The operations that change the node's objects. */
function DdlMenuItems({ db, obj, group }: { db: string; obj?: ObjectRef_Serialize; group?: Group }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const connection = useContext(DdlConnection);
  if (!connection) return null;
  const connId = connection.config.id;
  const pg = connection.config.kind === "Postgres";
  const open = useSchemaDialogs.getState().show;
  const item = (key: string, onSelect: () => void, destructive = false, name?: string) => (
    <ContextMenuItem key={key} variant={destructive ? "destructive" : "default"} onSelect={onSelect}>
      {t(`explorer.menu.${key}`, { name })}
    </ContextMenuItem>
  );
  const newTableItem = (schema: string | null) => item("new_table", () => void newTable(t, connId, db, schema));
  const items: ReactNode[] = [];
  if (group?.kind === "Table") items.push(newTableItem(group.schema));
  else if (group && EDITABLE_KINDS.has(group.kind)) {
    items.push(item("new_object", () => newObject(t, connection, group.kind, db, group.schema)));
  }
  if (obj?.kind === "Table") {
    const table = { database: obj.database, schema: obj.schema, name: obj.name };
    items.push(
      item("design_table", () => void designTable(t, connId, table)),
      item("rename_table", () => open({ kind: "rename_table", connection, table })),
      item("drop_table", () => void dropObject(client, connection, obj), true),
    );
  } else if (obj && EDITABLE_KINDS.has(obj.kind)) {
    const name = typeof obj.signature === "string" ? `${obj.name}(${obj.signature})` : obj.name;
    items.push(
      item("edit_object", () => void editObject(t, connId, obj)),
      item("drop_routine", () => void dropObject(client, connection, obj), true, name),
    );
  } else if (obj?.kind === "Database") {
    items.push(
      ...(pg
        ? [item("new_schema", () => open({ kind: "create_schema", connection, database: db }))]
        : [newTableItem(null), item("edit_database", () => open({ kind: "alter_database", connection, database: db }))]),
      item("drop_database", () => void dropDatabase(client, connection, db), true),
    );
  } else if (obj?.kind === "Schema") {
    items.push(
      newTableItem(obj.name),
      item("drop_schema", () => open({ kind: "drop_schema", connection, database: db, schema: obj.name }), true),
    );
  }
  if (items.length === 0) return null;
  return (
    <>
      <ContextMenuSeparator />
      {items}
    </>
  );
}

/** "New query here", "View DDL", "Copy name", the DDL operations and "Refresh", shared by every node. */
function NodeMenu(props: {
  connId: string;
  db: string;
  obj?: ObjectRef_Serialize;
  copyName: string;
  /** Set on an object group. */
  group?: Group;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const { connId, db, obj } = props;
  return (
    <>
      {obj && hasData(obj) ? (
        <ContextMenuItem onSelect={() => openTableTab(connId, obj)}>{t("explorer.menu.open_data")}</ContextMenuItem>
      ) : null}
      {obj ? <ContextMenuItem onSelect={() => openDdlTab(connId, obj)}>{t("explorer.menu.view_ddl")}</ContextMenuItem> : null}
      <ContextMenuItem onSelect={() => openQueryTab(t, connId, db)}>{t("explorer.menu.new_query")}</ContextMenuItem>
      <ContextMenuItem onSelect={() => copy(props.copyName)}>{t("explorer.menu.copy_name")}</ContextMenuItem>
      <DdlMenuItems db={db} obj={obj} group={props.group} />
      <ContextMenuSeparator />
      <ContextMenuItem onSelect={() => void client.invalidateQueries({ queryKey: explorerKeys.connection(connId) })}>
        {t("explorer.menu.refresh")}
      </ContextMenuItem>
    </>
  );
}

function DatabaseNode({
  connection,
  db,
  depth,
  children,
}: {
  connection: ConnectionView_Serialize;
  db: string;
  depth: number;
  /** While filtering: the matches inside, shown expanded instead of the database's tree. */
  children?: ReactNode;
}) {
  const connId = connection.config.id;
  const key = `${connId}/${db}`;
  const obj: ObjectRef_Serialize = { kind: "Database", database: db, schema: null, name: db, parent: null, signature: null };
  const pg = connection.config.kind === "Postgres";
  const client = useQueryClient();
  return (
    <Node
      nodeKey={key}
      depth={depth}
      kind="Database"
      label={db}
      onRefresh={() => {
        void client.invalidateQueries({ queryKey: ["explorer", connId, "schemas", db] });
        void client.invalidateQueries({ queryKey: ["explorer", connId, "objects", db] });
      }}
      forceExpanded={children !== undefined}
      menu={<NodeMenu connId={connId} db={db} obj={obj} copyName={db} />}
    >
      {children ?? (
        <>
          {pg ? (
            <SchemaList connId={connId} db={db} depth={depth + 1} />
          ) : (
            <KindGroups connId={connId} db={db} schema={null} kinds={MYSQL_KINDS} depth={depth + 1} parentKey={key} />
          )}
          <DatabaseSavedQueries connId={connId} db={db} depth={depth + 1} />
        </>
      )}
    </Node>
  );
}

function SchemaList({ connId, db, depth }: { connId: string; db: string; depth: number }) {
  const errorText = useErrorText();
  const schemas = useSchemas(connId, db, true);
  return (
    <>
      <Status depth={depth - 1} loading={schemas.isPending} error={schemas.error ? errorText(schemas.error) : null} />
      {schemas.data?.map((schema) => (
        <SchemaNode key={schema} connId={connId} db={db} schema={schema} depth={depth} />
      ))}
      {schemas.data?.length === 0 ? <Empty depth={depth - 1} /> : null}
    </>
  );
}

/** A Postgres schema: its object kinds (or, while filtering, `children` instead, expanded). */
function SchemaNode(props: { connId: string; db: string; schema: string; depth: number; children?: ReactNode }) {
  const { connId, db, schema, depth } = props;
  const client = useQueryClient();
  const key = `${connId}/${db}/${schema}`;
  const obj: ObjectRef_Serialize = { kind: "Schema", database: db, schema, name: schema, parent: null, signature: null };
  return (
    <Node
      nodeKey={key}
      depth={depth}
      kind="Schema"
      label={schema}
      forceExpanded={props.children !== undefined}
      onRefresh={() => void client.invalidateQueries({ queryKey: ["explorer", connId, "objects", db, schema] })}
      menu={<NodeMenu connId={connId} db={db} obj={obj} copyName={schema} />}
    >
      {props.children ?? <KindGroups connId={connId} db={db} schema={schema} kinds={PG_KINDS} depth={depth + 1} parentKey={key} />}
    </Node>
  );
}

function KindGroups(props: {
  connId: string;
  db: string;
  schema: string | null;
  kinds: ObjectKind[];
  depth: number;
  parentKey: string;
}) {
  return (
    <>
      {props.kinds.map((kind) => (
        <KindGroup key={kind} {...props} kind={kind} />
      ))}
    </>
  );
}

/** "Tables (42)": the objects of one kind, read when first expanded. */
function KindGroup(props: { connId: string; db: string; schema: string | null; kind: ObjectKind; depth: number; parentKey: string }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const { connId, db, schema, kind, depth } = props;
  const key = `${props.parentKey}/${kind}`;
  const expanded = useExplorerUi((s) => s.expanded[key] === true);
  const objects = useObjects(connId, { database: db, schema, kind }, expanded);
  const client = useQueryClient();
  const refresh = () =>
    void client.invalidateQueries({ queryKey: explorerKeys.objects(connId, { database: db, schema, kind }) });
  const label = objects.data
    ? t("explorer.kind_count", { kind: t(`explorer.kind.${kind}`), count: objects.data.length })
    : t(`explorer.kind.${kind}`);
  return (
    <Node
      nodeKey={key}
      depth={depth}
      kind={kind}
      label={label}
      onRefresh={refresh}
      menu={<NodeMenu connId={connId} db={db} copyName={t(`explorer.kind.${kind}`)} group={{ kind, schema }} />}
    >
      <Status depth={depth} loading={objects.isPending} error={objects.error ? errorText(objects.error) : null} />
      {objects.data?.map((obj) => (
        <ObjectNode key={`${obj.parent ?? ""}/${obj.name}/${obj.signature ?? ""}`} connId={connId} obj={obj} depth={depth + 1} onRefresh={refresh} />
      ))}
      {objects.data?.length === 0 ? <Empty depth={depth} /> : null}
    </Node>
  );
}

/** An object; F5 / ⌘/Ctrl+R on it reads its kind's list again (`onRefresh`). */
function ObjectNode({
  connId,
  obj,
  depth,
  onRefresh,
}: {
  connId: string;
  obj: ObjectRef_Serialize;
  depth: number;
  onRefresh: () => void;
}) {
  // A Postgres overload shows its arguments; a trigger or index its table.
  const detail = typeof obj.signature === "string" ? `(${obj.signature})` : obj.parent;
  const label = detail ? (
    <>
      {obj.name} <span className="text-xs text-muted-foreground">{detail}</span>
    </>
  ) : (
    obj.name
  );
  const open = () => (hasData(obj) ? openTableTab(connId, obj) : openDdlTab(connId, obj));
  return (
    <Node
      nodeKey={`${connId}/${obj.database}/${obj.schema ?? ""}/${obj.kind}/${obj.parent ?? ""}/${obj.name}/${obj.signature ?? ""}`}
      depth={depth}
      kind={obj.kind}
      label={label}
      title={obj.schema ? `${obj.schema}.${obj.name}` : obj.name}
      leaf
      onOpen={open}
      onRefresh={onRefresh}
      menu={<NodeMenu connId={connId} db={obj.database} obj={obj} copyName={obj.name} />}
    />
  );
}
