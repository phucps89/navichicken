import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { useConnections, useOpenConnection } from "./queries";
import { type OpenConnectionInfo, useSessions } from "./sessionStore";

/** Whether a connection can be used: open, and its SSH tunnel not given up (`down` needs opening again). */
export function isUsable(info: OpenConnectionInfo | undefined): boolean {
  return info !== undefined && info.link !== "down";
}

/** [`isUsable`] for the connection `connId` (`false` without one). */
export function useConnectionUsable(connId: string | null | undefined): boolean {
  return useSessions((s) => (connId ? isUsable(s.open[connId]) : false));
}

/**
 * The line a tab shows while its connection cannot be used: not open
 * (closed by the user, never opened, or closed because its safety settings
 * were saved while it was open), lost (tunnel down) or deleted.
 * Offers to open it (again) unless it was deleted. Renders nothing while
 * the connection is usable.
 */
export function ConnectionClosedBar({ connId }: { connId: string | null }) {
  const { t } = useTranslation();
  const connections = useConnections();
  const connection = connections.data?.find((c) => c.config.id === connId);
  const info = useSessions((s) => (connId ? s.open[connId] : undefined));
  const opening = useSessions((s) => (connId ? s.opening[connId] === true : false));
  const closedBecause = useSessions((s) => (connId ? s.closedBecause[connId] : undefined));
  const openConnection = useOpenConnection();
  if (isUsable(info)) return null;
  const deleted = connId === null || (connections.data !== undefined && connection === undefined);
  const message = deleted
    ? "tabs.disconnected.deleted"
    : info?.link === "down"
      ? "tabs.disconnected.lost"
      : closedBecause === "settings_changed"
        ? "tabs.disconnected.settings_changed"
        : "tabs.disconnected.closed";
  return (
    <div role="status" className="flex items-center gap-2 border-b bg-muted/40 px-2 py-1 text-xs text-muted-foreground">
      <span>{t(message, { name: connection?.config.name ?? "" })}</span>
      {connection ? (
        <Button
          type="button"
          size="xs"
          variant="outline"
          disabled={openConnection.isPending || opening}
          onClick={() => openConnection.mutate(connection)}
        >
          {t("editor.open_connection")}
        </Button>
      ) : null}
    </div>
  );
}
