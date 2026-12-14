import { useQuery } from "@tanstack/react-query";
import { TREE_STALE_MS } from "@/features/explorer/queries";
import { commands } from "@/ipc/bindings";
import { call } from "@/ipc/client";

/**
 * Redis metadata keys. They sit under `["explorer", connId]`, so refreshing
 * a connection in the tree reads them again (the explorer filter ignores them).
 */
export const redisKeys = {
  overview: (connId: string) => ["explorer", connId, "redis_overview"] as const,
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
