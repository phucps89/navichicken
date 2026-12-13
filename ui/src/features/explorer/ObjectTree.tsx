import { useQueryClient } from "@tanstack/react-query";
import {
  ChevronDown,
  ChevronRight,
  Cog,
  Database,
  Eye,
  FolderTree,
  Hash,
  Layers,
  type LucideIcon,
  SquareFunction,
  Table2,
  Zap,
} from "lucide-react";
import type { KeyboardEvent, ReactNode } from "react";
import { useTranslation } from "react-i18next";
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
import { explorerKeys, useDatabases, useObjects, useSchemas } from "./queries";

const MYSQL_KINDS: ObjectKind[] = ["Table", "View", "Procedure", "Function", "Trigger"];
const PG_KINDS: ObjectKind[] = ["Table", "View", "Sequence", "Function", "Procedure", "Trigger"];

const KIND_ICON: Partial<Record<ObjectKind, LucideIcon>> = {
  Table: Table2,
  View: Eye,
  Procedure: Cog,
  Function: SquareFunction,
  Trigger: Zap,
  Sequence: Hash,
};

const rowClass =
  "flex w-full cursor-default items-center gap-1.5 rounded-sm py-0.5 pr-1 text-sm outline-none select-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring";

const indent = (depth: number) => ({ paddingLeft: `${depth * 12 + 4}px` });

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
    <div role="group" aria-label={t("explorer.objects_of", { name: connection.config.name })}>
      <Status depth={depth} loading={databases.isPending} error={databases.error ? errorText(databases.error) : null} />
      {databases.data?.map((db) => (
        <DatabaseNode key={db} connection={connection} db={db} depth={depth} />
      ))}
      {databases.data?.length === 0 ? <Empty depth={depth} /> : null}
    </div>
  );
}

function Status({ depth, loading, error }: { depth: number; loading: boolean; error: string | null }) {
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

function Empty({ depth }: { depth: number }) {
  const { t } = useTranslation();
  return (
    <p className="py-0.5 text-xs text-muted-foreground" style={indent(depth + 1)}>
      {t("explorer.empty")}
    </p>
  );
}

/** One expandable row with its context menu, and its children when expanded. */
function Node(props: {
  nodeKey: string;
  depth: number;
  icon: LucideIcon;
  label: ReactNode;
  title?: string;
  menu: ReactNode;
  children?: ReactNode;
  /** Leaf nodes cannot expand. */
  leaf?: boolean;
  onOpen?: () => void;
  /** F5 / ⌘/Ctrl+R: reads the node's children again. */
  onRefresh?: () => void;
}) {
  const expanded = useExplorerUi((s) => s.expanded[props.nodeKey] === true);
  const toggle = useExplorerUi((s) => s.toggle);
  const Chevron = expanded ? ChevronDown : ChevronRight;
  const Icon = props.icon;
  const activate = () => (props.leaf ? props.onOpen?.() : toggle(props.nodeKey));
  const onKeyDown = (e: KeyboardEvent) => {
    if (handleShortcuts(e, { "tree.refresh": props.onRefresh })) return;
    if (matches("tree.open", e) || (!props.leaf && e.key === " ")) {
      e.preventDefault();
      activate();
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
            onDoubleClick={props.leaf ? props.onOpen : undefined}
            onKeyDown={onKeyDown}
          >
            {props.leaf ? (
              <span className="size-4 shrink-0" aria-hidden />
            ) : (
              <Chevron className="size-4 shrink-0 text-muted-foreground" aria-hidden />
            )}
            <Icon className="size-4 shrink-0 text-muted-foreground" aria-hidden />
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

/** "New query here", "View DDL", "Copy name" and "Refresh", shared by every node. */
function NodeMenu(props: { connId: string; db: string; obj?: ObjectRef_Serialize; copyName: string }) {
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
      <ContextMenuSeparator />
      <ContextMenuItem onSelect={() => void client.invalidateQueries({ queryKey: explorerKeys.connection(connId) })}>
        {t("explorer.menu.refresh")}
      </ContextMenuItem>
    </>
  );
}

function DatabaseNode({ connection, db, depth }: { connection: ConnectionView_Serialize; db: string; depth: number }) {
  const connId = connection.config.id;
  const key = `${connId}/${db}`;
  const obj: ObjectRef_Serialize = { kind: "Database", database: db, schema: null, name: db, parent: null };
  const pg = connection.config.kind === "Postgres";
  const client = useQueryClient();
  return (
    <Node
      nodeKey={key}
      depth={depth}
      icon={Database}
      label={db}
      onRefresh={() => {
        void client.invalidateQueries({ queryKey: ["explorer", connId, "schemas", db] });
        void client.invalidateQueries({ queryKey: ["explorer", connId, "objects", db] });
      }}
      menu={<NodeMenu connId={connId} db={db} obj={obj} copyName={db} />}
    >
      {pg ? (
        <SchemaList connId={connId} db={db} depth={depth + 1} />
      ) : (
        <KindGroups connId={connId} db={db} schema={null} kinds={MYSQL_KINDS} depth={depth + 1} parentKey={key} />
      )}
    </Node>
  );
}

function SchemaList({ connId, db, depth }: { connId: string; db: string; depth: number }) {
  const errorText = useErrorText();
  const client = useQueryClient();
  const schemas = useSchemas(connId, db, true);
  return (
    <>
      <Status depth={depth - 1} loading={schemas.isPending} error={schemas.error ? errorText(schemas.error) : null} />
      {schemas.data?.map((schema) => {
        const key = `${connId}/${db}/${schema}`;
        const obj: ObjectRef_Serialize = { kind: "Schema", database: db, schema, name: schema, parent: null };
        return (
          <Node
            key={schema}
            nodeKey={key}
            depth={depth}
            icon={Layers}
            label={schema}
            onRefresh={() => void client.invalidateQueries({ queryKey: ["explorer", connId, "objects", db, schema] })}
            menu={<NodeMenu connId={connId} db={db} obj={obj} copyName={schema} />}
          >
            <KindGroups connId={connId} db={db} schema={schema} kinds={PG_KINDS} depth={depth + 1} parentKey={key} />
          </Node>
        );
      })}
      {schemas.data?.length === 0 ? <Empty depth={depth - 1} /> : null}
    </>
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
      icon={FolderTree}
      label={label}
      onRefresh={refresh}
      menu={<NodeMenu connId={connId} db={db} copyName={t(`explorer.kind.${kind}`)} />}
    >
      <Status depth={depth} loading={objects.isPending} error={objects.error ? errorText(objects.error) : null} />
      {objects.data?.map((obj) => (
        <ObjectNode key={`${obj.parent ?? ""}/${obj.name}`} connId={connId} obj={obj} depth={depth + 1} onRefresh={refresh} />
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
  const icon = KIND_ICON[obj.kind] ?? Table2;
  const label = obj.parent ? (
    <>
      {obj.name} <span className="text-xs text-muted-foreground">{obj.parent}</span>
    </>
  ) : (
    obj.name
  );
  const open = () => (hasData(obj) ? openTableTab(connId, obj) : openDdlTab(connId, obj));
  return (
    <Node
      nodeKey={`${connId}/${obj.database}/${obj.schema ?? ""}/${obj.kind}/${obj.parent ?? ""}/${obj.name}`}
      depth={depth}
      icon={icon}
      label={label}
      title={obj.schema ? `${obj.schema}.${obj.name}` : obj.name}
      leaf
      onOpen={open}
      onRefresh={onRefresh}
      menu={<NodeMenu connId={connId} db={obj.database} obj={obj} copyName={obj.name} />}
    />
  );
}
