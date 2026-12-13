import type { TFunction } from "i18next";
import type { ObjectRef_Serialize } from "@/ipc/bindings";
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
    title: obj.name,
    connId,
    database: obj.database,
    object: obj,
  });
}

/** Whether double-clicking an object of this kind opens its data. */
export function hasData(obj: ObjectRef_Serialize): boolean {
  return obj.kind === "Table" || obj.kind === "View";
}
