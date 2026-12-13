import { AlertTriangle } from "lucide-react";
import { useTranslation } from "react-i18next";
import { useConnections } from "@/features/connections/queries";
import { type OpenConnectionInfo, useSessions } from "@/features/connections/sessionStore";
import { EnvBadge } from "@/features/safety/EnvBadge";
import { envStyles } from "@/features/safety/envStyles";
import type { ConnectionView_Serialize } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { useAppInfo } from "./queries";
import { useTabs } from "./tabsStore";

const LINK_DOT = { connected: "bg-green-500", reconnecting: "bg-amber-500", down: "bg-destructive" } as const;

export function StatusBar() {
  const { t, i18n } = useTranslation();
  const { data: info } = useAppInfo();
  const { data: connections } = useConnections();
  // The active tab's connection when it is open, else the connection opened last.
  const tabConnId = useTabs((s) => s.tabs.find((tab) => tab.id === s.activeId)?.connId ?? null);
  const shownId = useSessions((s) => (tabConnId && s.open[tabConnId] ? tabConnId : s.active));
  const active = useSessions((s) => (shownId ? s.open[shownId] : undefined));
  const connection = active ? connections?.find((c) => c.config.id === active.view.conn_id) : undefined;
  const env = connection ? envStyles(connection.config.environment) : null;
  return (
    <footer
      className={cn(
        "flex h-6 shrink-0 items-center gap-2 border-t px-2 text-xs text-muted-foreground",
        env && ["border-t-2", env.border],
      )}
    >
      <ActiveConnection active={active} connection={connection} />
      <span className="ml-auto">{info ? t("status.version", { version: info.version }) : null}</span>
      <span aria-hidden>·</span>
      <span>{t(`language.${i18n.language === "vi" ? "vi" : "en"}`)}</span>
    </footer>
  );
}

/** The shown connection: environment, name, server product and version, tunnel and warnings. */
function ActiveConnection({
  active,
  connection,
}: {
  active: OpenConnectionInfo | undefined;
  connection: ConnectionView_Serialize | undefined;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  if (!active) {
    return (
      <>
        <span className="size-2 rounded-full bg-muted-foreground/40" aria-hidden />
        <span>{t("status.not_connected")}</span>
      </>
    );
  }
  const { view, link } = active;
  const warnings = view.warnings.map((w) => errorText(w)).join("\n");
  return (
    <>
      <span className={cn("size-2 rounded-full", LINK_DOT[link])} aria-hidden />
      {connection ? (
        <>
          <EnvBadge environment={connection.config.environment} />
          <span className="font-medium text-foreground">{connection.config.name}</span>
        </>
      ) : null}
      <span>{t("status.server", { product: view.server.product, version: view.server.version })}</span>
      {view.via_tunnel ? <span>{t("status.via_ssh")}</span> : null}
      {link === "reconnecting" ? <span className="text-amber-600">{t("status.reconnecting")}</span> : null}
      {link === "down" ? <span className="text-destructive">{t("status.down")}</span> : null}
      {view.warnings.length > 0 ? (
        <span className="flex items-center gap-1 text-amber-600 dark:text-amber-400" title={warnings}>
          <AlertTriangle className="size-3" aria-hidden />
          {t("status.warnings", { count: view.warnings.length })}
        </span>
      ) : null}
    </>
  );
}
