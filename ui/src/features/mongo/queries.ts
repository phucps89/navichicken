import { useQuery } from "@tanstack/react-query";
import { TREE_STALE_MS } from "@/features/explorer/queries";
import { commands, type DocTarget } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/**
 * MongoDB metadata keys. They sit under `["explorer", connId]`, so refreshing
 * a connection in the tree reads them again (the explorer filter ignores them).
 */
export const mongoKeys = {
  databases: (connId: string) => ["explorer", connId, "mongo_databases"] as const,
  collections: (connId: string, db: string) => ["explorer", connId, "mongo_collections", db] as const,
  indexes: (connId: string, target: DocTarget) =>
    ["explorer", connId, "mongo_indexes", target.database, target.collection] as const,
};

export function useMongoDatabases(connId: string, enabled = true) {
  return useQuery({
    queryKey: mongoKeys.databases(connId),
    queryFn: () => call(commands.mongoListDatabases(connId)),
    enabled,
    staleTime: TREE_STALE_MS,
  });
}

/** Collections, views and time-series collections of `db`. */
export function useMongoCollections(connId: string, db: string, enabled = true) {
  return useQuery({
    queryKey: mongoKeys.collections(connId, db),
    queryFn: () => call(commands.mongoListCollections(connId, db)),
    enabled,
    staleTime: TREE_STALE_MS,
  });
}

export function useMongoIndexes(connId: string, target: DocTarget, enabled = true) {
  return useQuery({
    queryKey: mongoKeys.indexes(connId, target),
    queryFn: () => call(commands.mongoListIndexes(connId, target)),
    enabled,
    staleTime: TREE_STALE_MS,
  });
}
