import { useQuery } from "@tanstack/react-query";
import { TREE_STALE_MS } from "@/features/explorer/queries";
import { commands, type IpcBytes } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { bytesId } from "./bytes";

/**
 * Redis metadata keys. They sit under `["explorer", connId]`, so refreshing
 * a connection in the tree reads them again (the explorer filter ignores them).
 */
export const redisKeys = {
  overview: (connId: string) => ["explorer", connId, "redis_overview"] as const,
  /** One key's type, TTL, length, encoding and memory (the key by its bytes). */
  keyInfo: (connId: string, db: number, key: IpcBytes) => ["explorer", connId, "redis_key_info", db, bytesId(key)] as const,
  /** Every window read of one key's value (the key by its bytes); viewers add what they read. */
  value: (connId: string, db: number, key: IpcBytes) => ["explorer", connId, "redis_value", db, bytesId(key)] as const,
  /** `INFO`, `CLIENT LIST` and `SLOWLOG GET` of one node (`null`: the default node). */
  serverInfo: (connId: string, node: string | null) => ["explorer", connId, "redis_server_info", node] as const,
  clientList: (connId: string, node: string | null) => ["explorer", connId, "redis_client_list", node] as const,
  slowlog: (connId: string, node: string | null, count: number) => ["explorer", connId, "redis_slowlog", node, count] as const,
};

/** Mode, nodes, databases with their key counts, and the key separator. */
export function useRedisOverview(connId: string | null, enabled = true) {
  return useQuery({
    queryKey: redisKeys.overview(connId ?? ""),
    queryFn: () => call(commands.redisOverview(connId!)),
    enabled: enabled && connId !== null,
    staleTime: TREE_STALE_MS,
  });
}

/**
 * Type, TTL, length, encoding and memory of `key` (sent as given: the
 * scan's own bytes); `null` when the key no longer exists. Read again each
 * time the key is selected, and by `refetch`.
 */
export function useRedisKeyInfo(connId: string, db: number, key: IpcBytes) {
  return useQuery({
    queryKey: redisKeys.keyInfo(connId, db, key),
    queryFn: () => call(commands.redisKeyInfo(connId, db, key)),
  });
}
