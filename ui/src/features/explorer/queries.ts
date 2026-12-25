import { useQuery } from "@tanstack/react-query";
import { commands, type ObjectRef_Serialize, type ObjectScope_Deserialize } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/** Tree data is kept until the user refreshes it (or for this long). */
export const TREE_STALE_MS = 5 * 60 * 1000;

/** Everything under `["explorer", connId]` is one connection's metadata (refresh invalidates it). */
export const explorerKeys = {
  connection: (connId: string) => ["explorer", connId] as const,
  databases: (connId: string) => ["explorer", connId, "databases"] as const,
  schemas: (connId: string, db: string) => ["explorer", connId, "schemas", db] as const,
  objects: (connId: string, scope: ObjectScope_Deserialize) =>
    ["explorer", connId, "objects", scope.database, scope.schema ?? null, scope.kind] as const,
  ddl: (connId: string, obj: ObjectRef_Serialize) =>
    ["explorer", connId, "ddl", obj.kind, obj.database, obj.schema, obj.name, obj.parent, obj.signature] as const,
};

/** The query of a connection's database list (also read by the explorer filter). */
export function databasesQuery(connId: string) {
  return {
    queryKey: explorerKeys.databases(connId),
    queryFn: () => call(commands.listDatabases(connId)),
    staleTime: TREE_STALE_MS,
  };
}

export function useDatabases(connId: string | null, enabled: boolean) {
  return useQuery({ ...databasesQuery(connId ?? ""), enabled: enabled && connId !== null });
}

export function useSchemas(connId: string, db: string, enabled: boolean) {
  return useQuery({
    queryKey: explorerKeys.schemas(connId, db),
    queryFn: () => call(commands.listSchemas(connId, db)),
    enabled,
    staleTime: TREE_STALE_MS,
  });
}

export function useObjects(connId: string, scope: ObjectScope_Deserialize, enabled: boolean) {
  return useQuery({
    queryKey: explorerKeys.objects(connId, scope),
    queryFn: () => call(commands.listObjects(connId, scope)),
    enabled,
    staleTime: TREE_STALE_MS,
  });
}

export function useDdl(connId: string | null, obj: ObjectRef_Serialize | undefined, enabled: boolean) {
  return useQuery({
    queryKey: obj ? explorerKeys.ddl(connId ?? "", obj) : ["explorer", "none"],
    queryFn: () => call(commands.objectDdl(connId!, obj!)),
    enabled: enabled && connId !== null && obj !== undefined,
  });
}
