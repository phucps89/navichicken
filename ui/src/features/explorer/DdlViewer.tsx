import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { Copy, RefreshCw } from "lucide-react";
import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import type { Tab } from "@/app/tabsStore";
import { Button } from "@/components/ui/button";
import { useConnections } from "@/features/connections/queries";
import { useSessions } from "@/features/connections/sessionStore";
import { envStyles } from "@/features/safety/envStyles";
import { baseExtensions, sqlLanguage } from "@/features/sql-editor/editorSetup";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { useDdl } from "./queries";

/** The DDL of a database object, read-only, with copy and refresh. */
export function DdlViewer({ tab, active }: { tab: Tab; active: boolean }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const connection = useConnections().data?.find((c) => c.config.id === tab.connId);
  const open = useSessions((s) => (tab.connId ? s.open[tab.connId] !== undefined : false));
  const ddl = useDdl(tab.connId, tab.object, open && active);
  const host = useRef<HTMLDivElement | null>(null);
  const view = useRef<EditorView | null>(null);
  const kind = connection?.config.kind;

  useEffect(() => {
    if (!host.current) return;
    const v = new EditorView({
      parent: host.current,
      state: EditorState.create({ extensions: [...baseExtensions(true), sqlLanguage(kind, {})] }),
    });
    view.current = v;
    return () => {
      view.current = null;
      v.destroy();
    };
  }, [kind]);

  useEffect(() => {
    const v = view.current;
    if (!v) return;
    v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: ddl.data ?? "" } });
  }, [ddl.data, kind]);

  const env = connection ? envStyles(connection.config.environment) : null;
  const obj = tab.object;
  return (
    <div className="flex h-full flex-col">
      <div
        role="toolbar"
        aria-label={t("ddl.toolbar")}
        className={cn("flex items-center gap-2 border-b-2 px-2 py-1", env?.border ?? "border-border")}
      >
        {env ? (
          <span className={cn("rounded px-1 text-[10px] leading-4 font-semibold", env.color)}>{t(env.label)}</span>
        ) : null}
        <span className="truncate text-sm font-medium">{connection?.config.name}</span>
        {obj ? (
          <span className="truncate text-sm text-muted-foreground">
            {t("ddl.title", {
              kind: t(`explorer.kind_one.${obj.kind}`),
              name: [obj.database, obj.schema, obj.name].filter(Boolean).join("."),
            })}
          </span>
        ) : null}
        <span className="ml-auto flex gap-1">
          <Button
            size="xs"
            variant="outline"
            disabled={!ddl.data}
            onClick={() => void navigator.clipboard?.writeText(ddl.data ?? "").catch(() => undefined)}
          >
            <Copy />
            {t("ddl.copy")}
          </Button>
          <Button size="xs" variant="outline" disabled={!open || ddl.isFetching} onClick={() => void ddl.refetch()}>
            <RefreshCw className={cn(ddl.isFetching && "animate-spin")} />
            {t("ddl.refresh")}
          </Button>
        </span>
      </div>
      {!open ? <p className="px-2 py-1 text-sm text-muted-foreground">{t("ddl.not_open")}</p> : null}
      {ddl.error ? (
        <p role="alert" className="px-2 py-1 text-sm text-destructive">
          {errorText(ddl.error)}
        </p>
      ) : null}
      <div ref={host} className="min-h-0 flex-1 overflow-hidden" />
    </div>
  );
}
