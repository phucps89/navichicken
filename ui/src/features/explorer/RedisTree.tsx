import { useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { openRedisTab } from "@/app/tabActions";
import { ContextMenuItem, ContextMenuSeparator } from "@/components/ui/context-menu";
import { redisKeys, useRedisOverview } from "@/features/redis/queries";
import type { ConnectionView_Serialize } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { Empty, Node as ExplorerNode, Status } from "./ObjectTree";

/**
 * The databases of an open Redis connection, with their key counts
 * (`redis_overview`): `db<n> (<keys>)`, or one `db0 (cluster)` on a cluster.
 * Activating one opens (or shows) its Redis tab.
 */
export function RedisTree({ connection, depth }: { connection: ConnectionView_Serialize; depth: number }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const client = useQueryClient();
  const connId = connection.config.id;
  const overview = useRedisOverview(connId);
  const cluster = overview.data?.mode === "cluster";
  // A cluster has database 0 only.
  const databases = cluster ? [{ index: 0, keys: 0 }] : (overview.data?.databases ?? []);
  const refresh = () => void client.invalidateQueries({ queryKey: redisKeys.overview(connId) });
  return (
    <div role="group" aria-label={t("explorer.objects_of", { name: connection.config.name })}>
      <Status depth={depth} loading={overview.isPending} error={overview.error ? errorText(overview.error) : null} />
      {databases.map((db) => {
        const open = () => openRedisTab(t, connId, db.index);
        return (
          <ExplorerNode
            key={db.index}
            nodeKey={`${connId}/redis/${db.index}`}
            depth={depth}
            kind="Database"
            label={cluster ? t("explorer.redis.db_cluster") : t("explorer.redis.db", { db: db.index, keys: db.keys })}
            leaf
            onOpen={open}
            onRefresh={refresh}
            menu={
              <>
                <ContextMenuItem onSelect={open}>{t("explorer.menu.open")}</ContextMenuItem>
                <ContextMenuSeparator />
                <ContextMenuItem onSelect={refresh}>{t("explorer.menu.refresh")}</ContextMenuItem>
              </>
            }
          />
        );
      })}
      {overview.data && databases.length === 0 ? <Empty depth={depth} /> : null}
    </div>
  );
}
