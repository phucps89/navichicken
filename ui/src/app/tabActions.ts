import type { TFunction } from "i18next";
import { defaultTabState } from "@/features/mongo/mongoTabState";
import type { ObjectEditState } from "@/features/object-editor/objectEditState";
import type { TableDesignState } from "@/features/table-design/designTabState";
import type { DocTarget, ObjectRef_Serialize } from "@/ipc/bindings";
import { useTabs } from "./tabsStore";

/**
 * Opens a new SQL tab on `connId` (and `database`), titled "Query N" unless
 * `saved` says it holds a saved query (then it takes that query's name; with
 * `verifyDatabase`, its database is checked before use, see `Tab.verifyDatabase`).
 */
export function openQueryTab(
  t: TFunction,
  connId: string,
  database: string | null,
  content = "",
  saved?: { id: string; name: string; verifyDatabase?: boolean },
): string {
  const n = useTabs.getState().tabs.filter((tab) => tab.kind === "sql").length + 1;
  return useTabs.getState().open({
    kind: "sql",
    title: saved?.name ?? t("tabs.query_title", { n }),
    savedQueryId: saved?.id,
    verifyDatabase: saved?.verifyDatabase && database !== null ? true : undefined,
    connId,
    database,
    content,
    cursor: content.length,
  });
}

/** Opens (or activates) the data tab of a table or view. */
export function openTableTab(connId: string, obj: ObjectRef_Serialize): string {
  return useTabs.getState().open({
    kind: "table",
    title: obj.name,
    connId,
    database: obj.database,
    table: { database: obj.database, schema: obj.schema, name: obj.name },
  });
}

/** Opens (or activates) the DDL tab of an object. */
export function openDdlTab(connId: string, obj: ObjectRef_Serialize): string {
  return useTabs.getState().open({
    kind: "ddl",
    title: typeof obj.signature === "string" ? `${obj.name}(${obj.signature})` : obj.name,
    connId,
    database: obj.database,
    object: obj,
  });
}

/** Whether double-clicking an object of this kind opens its data. */
export function hasData(obj: ObjectRef_Serialize): boolean {
  return obj.kind === "Table" || obj.kind === "View";
}

/** Opens (or activates) the Redis tab of database `db` of a connection. */
export function openRedisTab(t: TFunction, connId: string, db: number): string {
  return useTabs.getState().open({ kind: "redis", title: t("tabs.redis_title", { db }), connId, redisDb: db });
}

/**
 * Opens (or activates) the tab of a Mongo collection (or view), showing
 * `view` when given (a tab already open switches to it).
 */
export function openMongoCollectionTab(connId: string, target: DocTarget, view?: "documents" | "indexes"): string {
  const id = useTabs.getState().open({
    kind: "mongo_collection",
    title: target.collection,
    connId,
    database: target.database,
    target,
    mongoState: defaultTabState(target),
  });
  if (view) useTabs.getState().update(id, { mongoView: view });
  return id;
}

/** Opens a new Mongo query tab (find mode) on a collection, titled "Query N · <collection>". */
export function openMongoQueryTab(t: TFunction, connId: string, target: DocTarget): string {
  const n = useTabs.getState().tabs.filter((tab) => tab.kind === "mongo_query").length + 1;
  return useTabs.getState().open({
    kind: "mongo_query",
    title: t("tabs.mongo_query_title", { n, collection: target.collection }),
    connId,
    database: target.database,
    target,
    mongoState: defaultTabState(target),
  });
}

/** Opens a table designer; an existing table already open there is activated instead. */
export function openTableDesignTab(t: TFunction, connId: string, design: TableDesignState): string {
  return useTabs.getState().open({
    kind: "table_design",
    title: design.isNew ? t("table_design.new_tab_title") : t("table_design.tab_title", { name: design.table.name }),
    connId,
    database: design.table.database,
    design,
  });
}

/** Opens the editor of a view, routine or trigger; an existing object already open there is activated instead. */
export function openObjectEditTab(t: TFunction, connId: string, state: ObjectEditState): string {
  const { original, database } = state.edit;
  return useTabs.getState().open({
    kind: "object_edit",
    title: original ? t("object_editor.tab_title", { name: original.name }) : t("object_editor.new_tab_title"),
    connId,
    database,
    objectEdit: state,
  });
}
