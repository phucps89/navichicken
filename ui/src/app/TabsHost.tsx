import { X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { useConnections } from "@/features/connections/queries";
import { DdlViewer } from "@/features/explorer/DdlViewer";
import { envStyles } from "@/features/safety/envStyles";
import { useWindowTitle } from "@/features/safety/useWindowTitle";
import { SqlEditorTab } from "@/features/sql-editor/SqlEditorTab";
import { TableDataTab } from "@/features/table-data/TableDataTab";
import { useAutosaveError } from "@/features/sql-editor/useAutosaveTabs";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { type Tab, useTabs } from "./tabsStore";
import { ObjectKindIcon } from "@/features/explorer/objectKindIcon";

/**
 * The workspace tabs: a tab strip (environment colour on each tab) and the
 * tabs' content. Every tab stays mounted while open, hidden when inactive,
 * so editors keep their text, undo history, session and results. The window
 * title says "[PROD]" while the active tab is on a Prod connection.
 */
export function TabsHost() {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const tabs = useTabs((s) => s.tabs);
  const activeId = useTabs((s) => s.activeId);
  const autosave = useAutosaveError();
  const connections = useConnections().data;
  const activeConnId = tabs.find((tab) => tab.id === activeId)?.connId;
  const activeEnv = connections?.find((c) => c.config.id === activeConnId)?.config.environment ?? null;
  useWindowTitle(activeEnv);

  return (
    <main aria-label={t("tabs.title")} className="flex h-full flex-col">
      <div role="tablist" aria-label={t("tabs.title")} className="flex h-9 shrink-0 items-end gap-0.5 overflow-x-auto border-b bg-muted/40 px-1">
        {tabs.map((tab) => (
          <TabButton key={tab.id} tab={tab} active={tab.id === activeId} />
        ))}
      </div>
      {autosave.error ? (
        <p role="alert" className="border-b px-2 py-1 text-xs text-destructive">
          {autosave.phase === "load"
            ? t("tabs.load_failed", { message: errorText(autosave.error) })
            : t("tabs.save_failed", { message: errorText(autosave.error) })}
        </p>
      ) : null}
      {tabs.length === 0 ? (
        <div className="flex flex-1 items-center justify-center p-6 text-center text-muted-foreground">{t("tabs.empty")}</div>
      ) : null}
      {tabs.map((tab) => (
        <div
          key={tab.id}
          role="tabpanel"
          id={`tabpanel-${tab.id}`}
          aria-labelledby={`tab-${tab.id}`}
          hidden={tab.id !== activeId}
          className="min-h-0 flex-1"
        >
          <TabContent tab={tab} active={tab.id === activeId} />
        </div>
      ))}
    </main>
  );
}

function TabContent({ tab, active }: { tab: Tab; active: boolean }) {
  switch (tab.kind) {
    case "sql":
      return <SqlEditorTab tab={tab} active={active} />;
    case "ddl":
      return <DdlViewer tab={tab} active={active} />;
    case "table":
      return <TableDataTab tab={tab} active={active} />;
  }
}

function TabButton({ tab, active }: { tab: Tab; active: boolean }) {
  const { t } = useTranslation();
  const connection = useConnections().data?.find((c) => c.config.id === tab.connId);
  const env = connection ? envStyles(connection.config.environment) : null;
  const close = () => useTabs.getState().close(tab.id);
  const label = connection ? t("tabs.label", { title: tab.title, connection: connection.config.name }) : tab.title;
  return (
    <div
      // The environment colour is only the top bar: strong on the active tab,
      // faded on the others. The active tab is also the only white one, with
      // bold text, so it stands out from the grey inactive tabs.
      className={cn(
        "group flex h-8 max-w-60 shrink-0 items-center gap-1 rounded-t-md border border-b-0 pr-1 pl-2 text-xs transition-colors",
        active
          ? cn("border-x-border border-t-[3px] bg-background font-semibold text-foreground shadow-sm", env?.tabTop ?? "border-t-primary")
          : cn(
              "border-x-transparent border-t-2 bg-muted text-muted-foreground hover:bg-muted/60 hover:text-foreground",
              env?.tabTopMuted ?? "border-t-transparent",
            ),
      )}
      onAuxClick={(e) => {
        if (e.button === 1) close();
      }}
    >
      {tab.kind === "table" ? <ObjectKindIcon kind="Table" className="size-3.5" /> : null}
      {tab.kind === "ddl" && tab.object ? <ObjectKindIcon kind={tab.object.kind} className="size-3.5" /> : null}
      <button
        type="button"
        role="tab"
        id={`tab-${tab.id}`}
        aria-selected={active}
        aria-controls={`tabpanel-${tab.id}`}
        className="truncate outline-none focus-visible:underline"
        title={label}
        onClick={() => useTabs.getState().activate(tab.id)}
      >
        {label}
      </button>
      <button
        type="button"
        aria-label={t("tabs.close", { title: tab.title })}
        title={t("tabs.close", { title: tab.title })}
        className="rounded-sm p-0.5 opacity-60 hover:bg-accent hover:opacity-100"
        onClick={close}
      >
        <X className="size-3" />
      </button>
    </div>
  );
}
