import { useQueryClient } from "@tanstack/react-query";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import type { ConnectionView_Serialize, KeyEntry, KeyType } from "@/ipc/bindings";
import { redisKeys, useRedisKeyInfo } from "./queries";
import { HashViewer } from "./viewers/HashViewer";
import { ListViewer } from "./viewers/ListViewer";
import { SetViewer } from "./viewers/SetViewer";
import { StreamViewer } from "./viewers/StreamViewer";
import { StringViewer } from "./viewers/StringViewer";
import type { ViewerProps } from "./viewers/shared";
import { ZSetViewer } from "./viewers/ZSetViewer";

/** The viewer of a key type; module types (`Other`) only get a notice. */
function Viewer({ type, props }: { type: KeyType; props: ViewerProps }) {
  const { t } = useTranslation();
  switch (type.t) {
    case "string":
      return <StringViewer {...props} />;
    case "hash":
      return <HashViewer {...props} />;
    case "list":
      return <ListViewer {...props} />;
    case "set":
      return <SetViewer {...props} />;
    case "zset":
      return <ZSetViewer {...props} />;
    case "stream":
      return <StreamViewer {...props} />;
    case "other":
      return (
        <p role="status" className="text-sm text-muted-foreground">
          {t("redis.value.other_type", { type: type.v })}
        </p>
      );
  }
}

/**
 * The value of the selected key, in the viewer of its type
 * (`KeyInfo.key_type`, read by `KeyHeader` too). Nothing shows while the
 * type is unknown, or once the key is gone (the header says so).
 */
export function ValueEditor({ connection, db, entry }: { connection: ConnectionView_Serialize; db: number; entry: KeyEntry }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const connId = connection.config.id;
  const info = useRedisKeyInfo(connId, db, entry.key);
  const type = info.data?.key_type;
  if (!type) return null;
  return (
    <section aria-label={t("redis.value.section")} className="grid gap-2 border-t p-3">
      <div className="flex items-center gap-2">
        <h3 className="flex-1 text-sm font-semibold">{t("redis.value.section")}</h3>
        <Button type="button" variant="outline" size="sm" onClick={() => void client.invalidateQueries({ queryKey: redisKeys.value(connId, db, entry.key) })}>
          {t("redis.value.refresh")}
        </Button>
      </div>
      <Viewer type={type} props={{ connection, db, redisKey: entry.key }} />
    </section>
  );
}
