import { useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { openMongoCollectionTab, openMongoQueryTab } from "@/app/tabActions";
import { ContextMenuItem, ContextMenuSeparator } from "@/components/ui/context-menu";
import { mongoKeys, useMongoCollections, useMongoDatabases, useMongoIndexes } from "@/features/mongo/queries";
import type { CollectionInfo, ConnectionView_Serialize, DocTarget } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { useExplorerUi } from "./explorerStore";
import { Empty, Node as ExplorerNode, Status } from "./ObjectTree";
import { CollectionKindIcon } from "./objectKindIcon";

function copy(text: string) {
  void navigator.clipboard?.writeText(text).catch(() => undefined);
}

/** "Copy name" and "Refresh" (the whole connection's metadata), shared by every node. */
function CommonMenu({ connId, name }: { connId: string; name: string }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  return (
    <>
      <ContextMenuItem onSelect={() => copy(name)}>{t("explorer.menu.copy_name")}</ContextMenuItem>
      <ContextMenuSeparator />
      <ContextMenuItem onSelect={() => void client.invalidateQueries({ queryKey: ["explorer", connId] })}>
        {t("explorer.menu.refresh")}
      </ContextMenuItem>
    </>
  );
}

/**
 * The objects of an open MongoDB connection, read one level at a time as
 * nodes are expanded: databases → collections, views and time-series
 * collections → "Indexes (n)" → index names. Activating a collection (or
 * view) opens its documents tab; "New query" opens a query tab on it.
 */
export function MongoTree({ connection, depth }: { connection: ConnectionView_Serialize; depth: number }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const connId = connection.config.id;
  const databases = useMongoDatabases(connId);
  return (
    <div role="group" aria-label={t("explorer.objects_of", { name: connection.config.name })}>
      <Status depth={depth} loading={databases.isPending} error={databases.error ? errorText(databases.error) : null} />
      {databases.data?.map((db) => (
        <DatabaseNode key={db} connId={connId} db={db} depth={depth} />
      ))}
      {databases.data?.length === 0 ? <Empty depth={depth} /> : null}
    </div>
  );
}

function DatabaseNode({ connId, db, depth }: { connId: string; db: string; depth: number }) {
  const client = useQueryClient();
  return (
    <ExplorerNode
      nodeKey={`${connId}/mongo/${db}`}
      depth={depth}
      kind="Database"
      label={db}
      onRefresh={() => void client.invalidateQueries({ queryKey: mongoKeys.collections(connId, db) })}
      menu={<CommonMenu connId={connId} name={db} />}
    >
      <Collections connId={connId} db={db} depth={depth + 1} />
    </ExplorerNode>
  );
}

function Collections({ connId, db, depth }: { connId: string; db: string; depth: number }) {
  const errorText = useErrorText();
  const collections = useMongoCollections(connId, db);
  return (
    <>
      <Status depth={depth - 1} loading={collections.isPending} error={collections.error ? errorText(collections.error) : null} />
      {collections.data?.map((info) => (
        <CollectionNode key={info.name} connId={connId} db={db} info={info} depth={depth} />
      ))}
      {collections.data?.length === 0 ? <Empty depth={depth - 1} /> : null}
    </>
  );
}

function CollectionNode({ connId, db, info, depth }: { connId: string; db: string; info: CollectionInfo; depth: number }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const target: DocTarget = { database: db, collection: info.name };
  const key = `${connId}/mongo/${db}/${info.name}`;
  // A view has no indexes of its own.
  const view = info.kind === "view";
  return (
    <ExplorerNode
      nodeKey={key}
      depth={depth}
      icon={<CollectionKindIcon kind={info.kind} />}
      label={info.name}
      leaf={view}
      onOpen={() => openMongoCollectionTab(connId, target)}
      onRefresh={() => void client.invalidateQueries({ queryKey: mongoKeys.collections(connId, db) })}
      menu={
        <>
          <ContextMenuItem onSelect={() => openMongoCollectionTab(connId, target)}>{t("explorer.menu.open_data")}</ContextMenuItem>
          <ContextMenuItem onSelect={() => openMongoQueryTab(t, connId, target)}>{t("explorer.menu.new_query")}</ContextMenuItem>
          <CommonMenu connId={connId} name={info.name} />
        </>
      }
    >
      {view ? null : <IndexGroup connId={connId} target={target} depth={depth + 1} parentKey={key} />}
    </ExplorerNode>
  );
}

/**
 * "Indexes (n)": the collection's indexes, read when first expanded. The
 * group and each index offer "Manage indexes" (the collection tab's index
 * manager).
 */
function IndexGroup({ connId, target, depth, parentKey }: { connId: string; target: DocTarget; depth: number; parentKey: string }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const client = useQueryClient();
  const key = `${parentKey}/indexes`;
  const expanded = useExplorerUi((s) => s.expanded[key] === true);
  const indexes = useMongoIndexes(connId, target, expanded);
  const refresh = () => void client.invalidateQueries({ queryKey: mongoKeys.indexes(connId, target) });
  // Create and drop live in the collection tab's index manager.
  const manage = (
    <ContextMenuItem onSelect={() => openMongoCollectionTab(connId, target, "indexes")}>{t("explorer.menu.manage_indexes")}</ContextMenuItem>
  );
  return (
    <ExplorerNode
      nodeKey={key}
      depth={depth}
      kind="Index"
      label={indexes.data ? t("explorer.mongo.indexes_count", { count: indexes.data.length }) : t("explorer.mongo.indexes")}
      onRefresh={refresh}
      menu={
        <>
          {manage}
          <CommonMenu connId={connId} name={t("explorer.mongo.indexes")} />
        </>
      }
    >
      <Status depth={depth} loading={indexes.isPending} error={indexes.error ? errorText(indexes.error) : null} />
      {indexes.data?.map((index) => (
        <ExplorerNode
          key={index.name}
          nodeKey={`${key}/${index.name}`}
          depth={depth + 1}
          kind="Index"
          label={index.name}
          leaf
          onRefresh={refresh}
          menu={
            <>
              {manage}
              <CommonMenu connId={connId} name={index.name} />
            </>
          }
        />
      ))}
      {indexes.data?.length === 0 ? <Empty depth={depth} /> : null}
    </ExplorerNode>
  );
}
