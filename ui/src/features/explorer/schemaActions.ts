import type { QueryClient } from "@tanstack/react-query";
import type { TFunction } from "i18next";
import { create } from "zustand";
import { openObjectEditTab, openTableDesignTab } from "@/app/tabActions";
import { useTabs } from "@/app/tabsStore";
import { loadObjectState } from "@/features/object-editor/queries";
import { templateFor } from "@/features/object-editor/objectTemplates";
import { gatedCall } from "@/features/safety/useGatedCall";
import type { TableDesignState } from "@/features/table-design/designTabState";
import { i18n } from "@/i18n";
import {
  commands,
  type ConnectionView_Serialize,
  type DataSourceKind,
  type DdlApplyReport_Serialize,
  type DriverInfoView,
  type GatedOutcome_Serialize,
  type ObjectKind,
  type ObjectOp_Deserialize,
  type ObjectRef_Serialize,
  type TableDesign_Serialize,
  type TableRef_Serialize,
} from "@/ipc/bindings";
import { call, IpcErrorException } from "@/ipc/client";
import { explorerKeys } from "./queries";

/** The explorer's open dialog (`SchemaDialogs` shows it). */
export type SchemaDialog =
  | { kind: "create_database"; connection: ConnectionView_Serialize }
  | { kind: "alter_database"; connection: ConnectionView_Serialize; database: string }
  | { kind: "create_schema"; connection: ConnectionView_Serialize; database: string }
  | { kind: "drop_schema"; connection: ConnectionView_Serialize; database: string; schema: string }
  | { kind: "rename_table"; connection: ConnectionView_Serialize; table: TableRef_Serialize }
  /** A menu action that failed. */
  | { kind: "error"; error: unknown };

interface SchemaDialogsState {
  dialog: SchemaDialog | null;
  /** The dialog whose submit is in flight: it cannot be closed. */
  pending: SchemaDialog | null;
  show: (dialog: SchemaDialog | null) => void;
}

export const useSchemaDialogs = create<SchemaDialogsState>((set) => ({
  dialog: null,
  pending: null,
  show: (dialog) => set({ dialog }),
}));

const failed = (error: unknown) => useSchemaDialogs.getState().show({ kind: "error", error });

export function supportsDdl(kind: DataSourceKind, drivers: DriverInfoView[] | undefined): boolean {
  return drivers?.find((d) => d.kind === kind)?.capabilities.includes("ddl") ?? false;
}

/**
 * Runs one operation through the safety gate. `false`: the gate blocked it or
 * the user cancelled. The server's refusal throws. Once it ran, or the call
 * failed and may have, the connection's tree is read again.
 */
async function applyOp(
  client: QueryClient,
  connection: ConnectionView_Serialize,
  run: (token: string | null) => Promise<GatedOutcome_Serialize<DdlApplyReport_Serialize>>,
): Promise<boolean> {
  const refresh = () => void client.invalidateQueries({ queryKey: explorerKeys.connection(connection.config.id) });
  const report = await gatedCall(connection, run).catch((e: unknown) => {
    refresh();
    throw e;
  });
  if (!report) return false;
  refresh();
  if (report.failure) throw new IpcErrorException(report.failure.error);
  return true;
}

/** Tells the open designer of `table` that the explorer dropped or renamed it; a rename moves it to `newName`. */
export function markDesignTabsStale(connId: string, table: TableRef_Serialize, why: "dropped" | "renamed", newName?: string) {
  const { tabs, update } = useTabs.getState();
  for (const tab of tabs) {
    const design = tab.design;
    if (tab.kind !== "table_design" || tab.connId !== connId || !design || design.isNew) continue;
    const { database, schema, name } = design.table;
    if (database !== table.database || schema !== table.schema || name !== table.name) continue;
    update(tab.id, {
      designStale: why,
      ...(newName === undefined
        ? {}
        : {
            title: i18n.t("table_design.tab_title", { name: newName }),
            design: {
              ...design,
              table: { ...design.table, name: newName },
              // An older logged rename would send the reload back to its name.
              applied: design.applied?.filter((c) => c.kind !== "rename_table") ?? null,
            },
          }),
    });
  }
}

/** Marks the open editors of a dropped object (and of a dropped table's triggers) as dropped. */
function markObjectTabsDropped(connId: string, dropped: ObjectRef_Serialize) {
  const { tabs, update } = useTabs.getState();
  for (const tab of tabs) {
    const object = tab.objectEdit?.edit.original;
    if (tab.connId !== connId || !object || object.database !== dropped.database || object.schema !== dropped.schema) continue;
    const same = object.kind === dropped.kind && object.name === dropped.name && object.signature === dropped.signature;
    const trigger = dropped.kind === "Table" && object.kind === "Trigger" && object.parent === dropped.name;
    if (same || trigger) update(tab.id, { designStale: "dropped" });
  }
}

/** Marks the open tabs inside a dropped database (or its `schema`) as dropped. */
function markDroppedInside(connId: string, database: string, schema?: string) {
  const { tabs, update } = useTabs.getState();
  for (const tab of tabs) {
    if (tab.connId !== connId) continue;
    const at = tab.kind === "table_design" ? tab.design?.table : tab.kind === "object_edit" ? tab.objectEdit?.edit : undefined;
    if (at?.database !== database || (schema !== undefined && at.schema !== schema)) continue;
    update(tab.id, { designStale: "dropped" });
  }
}

/** Drops a table, view, routine or trigger (a Postgres overload by its `signature`). */
export async function dropObject(client: QueryClient, connection: ConnectionView_Serialize, obj: ObjectRef_Serialize) {
  const connId = connection.config.id;
  try {
    const ran = await applyOp(client, connection, (token) => call(commands.dropObject(connId, obj, token)));
    if (!ran) return;
    markObjectTabsDropped(connId, obj);
    if (obj.kind === "Table") {
      markDesignTabsStale(connId, { database: obj.database, schema: obj.schema, name: obj.name }, "dropped");
    }
  } catch (e) {
    failed(e);
  }
}

export async function dropDatabase(client: QueryClient, connection: ConnectionView_Serialize, name: string) {
  const connId = connection.config.id;
  try {
    if (await applyOp(client, connection, (token) => call(commands.dropDatabase(connId, name, token)))) {
      markDroppedInside(connId, name);
    }
  } catch (e) {
    failed(e);
  }
}

export function createDatabase(client: QueryClient, connection: ConnectionView_Serialize, op: ObjectOp_Deserialize) {
  return applyOp(client, connection, (token) => call(commands.createDatabase(connection.config.id, op, token)));
}

export function alterDatabase(
  client: QueryClient,
  connection: ConnectionView_Serialize,
  name: string,
  charset: string,
  collation: string,
) {
  return applyOp(client, connection, (token) => call(commands.alterDatabase(connection.config.id, name, charset, collation, token)));
}

export function createSchema(client: QueryClient, connection: ConnectionView_Serialize, database: string, name: string) {
  return applyOp(client, connection, (token) => call(commands.createSchema(connection.config.id, database, name, token)));
}

export async function dropSchema(
  client: QueryClient,
  connection: ConnectionView_Serialize,
  database: string,
  name: string,
  cascade: boolean,
) {
  const connId = connection.config.id;
  const ran = await applyOp(client, connection, (token) => call(commands.dropSchema(connId, database, name, cascade, token)));
  if (ran) markDroppedInside(connId, database, name);
  return ran;
}

export async function renameTable(
  client: QueryClient,
  connection: ConnectionView_Serialize,
  table: TableRef_Serialize,
  newName: string,
) {
  const connId = connection.config.id;
  const ran = await applyOp(client, connection, (token) => call(commands.renameTable(connId, table, newName, token)));
  if (ran) markDesignTabsStale(connId, table, "renamed", newName);
  return ran;
}

function designState(loaded: TableDesign_Serialize, isNew: boolean): TableDesignState {
  const { table, fingerprint, capabilities } = loaded;
  return {
    table: table.table,
    isNew,
    original: isNew ? null : table,
    draft: table,
    fingerprint,
    capabilities,
    convertCharset: null,
    lockMode: "safe",
    applied: [],
  };
}

/** Opens the designer of an existing table. */
export async function designTable(t: TFunction, connId: string, table: TableRef_Serialize) {
  try {
    openTableDesignTab(t, connId, designState(await call(commands.loadTableModel(connId, table)), false));
  } catch (e) {
    failed(e);
  }
}

/** Opens the designer of a new table in `database` (and `schema`). */
export async function newTable(t: TFunction, connId: string, database: string, schema: string | null) {
  try {
    openTableDesignTab(t, connId, designState(await call(commands.newTableDesign(connId, database, schema)), true));
  } catch (e) {
    failed(e);
  }
}

/** Opens the editor of a new object, starting from its template. */
export function newObject(
  t: TFunction,
  connection: ConnectionView_Serialize,
  kind: ObjectKind,
  database: string,
  schema: string | null,
) {
  const text = templateFor(connection.config.kind, kind, { database, schema });
  openObjectEditTab(t, connection.config.id, {
    mode: "new",
    edit: { original: null, kind, database, schema, text, original_fingerprint: null },
  });
}

/** Opens the editor of an existing view, routine or trigger. */
export async function editObject(t: TFunction, connId: string, object: ObjectRef_Serialize) {
  try {
    openObjectEditTab(t, connId, await loadObjectState(connId, object));
  } catch (e) {
    failed(e);
  }
}
