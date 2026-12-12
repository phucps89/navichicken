import { AlertTriangle } from "lucide-react";
import { useTranslation } from "react-i18next";
import { useConnections } from "@/features/connections/queries";
import { useSessions } from "@/features/connections/sessionStore";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { useAppInfo } from "./queries";

const LINK_DOT = { connected: "bg-green-500", reconnecting: "bg-amber-500", down: "bg-destructive" } as const;

export function StatusBar() {
  const { t, i18n } = useTranslation();
  const { data: info } = useAppInfo();
  return (
    <footer className="flex h-6 shrink-0 items-center gap-2 border-t px-2 text-xs text-muted-foreground">
      <ActiveConnection />
      <span className="ml-auto">{info ? t("status.version", { version: info.version }) : null}</span>
      <span aria-hidden>·</span>
      <span>{t(`language.${i18n.language === "vi" ? "vi" : "en"}`)}</span>
    </footer>
  );
}

/** The active connection: name, server product and version, tunnel and warnings. */
function ActiveConnection() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const active = useSessions((s) => (s.active ? s.open[s.active] : undefined));
  const { data: connections } = useConnections();
  if (!active) {
    return (
      <>
        <span className="size-2 rounded-full bg-muted-foreground/40" aria-hidden />
        <span>{t("status.not_connected")}</span>
      </>
    );
  }
  const { view, link } = active;
  const name = connections?.find((c) => c.config.id === view.conn_id)?.config.name;
  const warnings = view.warnings.map((w) => errorText(w)).join("\n");
  return (
    <>
      <span className={cn("size-2 rounded-full", LINK_DOT[link])} aria-hidden />
      {name ? <span className="font-medium text-foreground">{name}</span> : null}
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
