import { Braces, X } from "lucide-react";
import { type PointerEvent as ReactPointerEvent, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuSeparator,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import { useConnections } from "@/features/connections/queries";
import { DdlViewer } from "@/features/explorer/DdlViewer";
import { CollectionKindIcon, ObjectKindIcon, objectKindIcon } from "@/features/explorer/objectKindIcon";
import { MongoCollectionTab } from "@/features/mongo/MongoCollectionTab";
import { ObjectEditorTab } from "@/features/object-editor/ObjectEditorTab";
import { MongoQueryTab } from "@/features/mongo/MongoQueryTab";
import { RedisTab } from "@/features/redis/RedisTab";
import { envStyles } from "@/features/safety/envStyles";
import { useWindowTitle } from "@/features/safety/useWindowTitle";
import { SqlEditorTab } from "@/features/sql-editor/SqlEditorTab";
import { TableDataTab } from "@/features/table-data/TableDataTab";
import { TableDesignTab } from "@/features/table-design/TableDesignTab";
import { flushTabs, scheduleSave } from "@/features/sql-editor/autosave";
import { useAutosaveError } from "@/features/sql-editor/useAutosaveTabs";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { Button } from "@/components/ui/button";
import { TabErrorBoundary } from "./ErrorBoundary";
import { TabIdContext, tabsWithUnsavedWork, useTabGuards } from "./tabGuards";
import { type Tab, useTabs } from "./tabsStore";
import { useTabDrag } from "./useTabDrag";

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
  const unreadable = useTabs((s) => s.unreadable.length);
  const closing = useTabs((s) => s.closing);
  const autosave = useAutosaveError();
  const connections = useConnections().data;
  const activeConnId = tabs.find((tab) => tab.id === activeId)?.connId;
  const activeEnv = connections?.find((c) => c.config.id === activeConnId)?.config.environment ?? null;
  useWindowTitle(activeEnv);
  const stripRef = useRef<HTMLDivElement>(null);
  const drag = useTabDrag(stripRef);
  const [askDiscard, setAskDiscard] = useState(false);
  // "Close others / to the right / to the left / all": asked first when a
  // tab to close would lose work (text, an open transaction, pending edits).
  const [closeMany, setCloseMany] = useState<{
    count: number;
    atRisk: number;
    /** Tabs holding a saved original definition, which closing deletes. */
    recovery: number;
    run: () => void;
  } | null>(null);
  const requestCloseMany = (ids: string[], run: () => void) => {
    const closing = useTabs.getState().tabs.filter((tab) => ids.includes(tab.id));
    const atRisk = tabsWithUnsavedWork(closing, useTabGuards.getState().guards).length;
    // As `close` guards one tab: an apply in flight holds the definition too.
    const recovery = closing.filter((tab) => tab.objectEdit?.recovery || tab.objectEdit?.applying).length;
    if (atRisk === 0 && recovery === 0) run();
    else setCloseMany({ count: closing.length, atRisk, recovery, run });
  };
  const draggedIndex = tabs.findIndex((tab) => tab.id === drag.draggingId);
  const dragged = draggedIndex >= 0 ? tabs[draggedIndex] : undefined;
  // No marker where dropping would leave the tab where it is.
  const dropIndex =
    dragged && drag.dropIndex !== null && drag.dropIndex !== draggedIndex && drag.dropIndex !== draggedIndex + 1
      ? drag.dropIndex
      : null;

  return (
    <main aria-label={t("tabs.title")} className="flex h-full flex-col">
      <div
        ref={stripRef}
        role="tablist"
        aria-label={t("tabs.title")}
        className={cn(
          "flex h-9 shrink-0 items-end gap-0.5 overflow-x-auto border-b bg-muted/40 px-1",
          drag.draggingId && "cursor-grabbing select-none",
        )}
      >
        {tabs.map((tab, index) => (
          <TabButton
            key={tab.id}
            tab={tab}
            active={tab.id === activeId}
            index={index}
            count={tabs.length}
            dragging={drag.draggingId === tab.id}
            dropMarker={
              dropIndex === null
                ? null
                : dropIndex === index
                  ? "before"
                  : dropIndex === tabs.length && index === tabs.length - 1
                    ? "after"
                    : null
            }
            onPointerDown={(e) => drag.onPointerDown(e, tab.id)}
            onCloseMany={requestCloseMany}
          />
        ))}
      </div>
      {dragged && drag.pointerX !== null ? (
        // A floating copy of the dragged tab that follows the pointer.
        <div
          aria-hidden
          data-testid="tab-drag-ghost"
          className="pointer-events-none fixed z-50 flex h-8 max-w-60 items-center gap-1 truncate rounded-t-md border border-b-0 border-blue-500 bg-background px-2 text-xs font-semibold text-foreground opacity-95 shadow-lg ring-2 ring-blue-500/40"
          style={{ left: drag.pointerX + 12, top: drag.stripTop + 16 }}
        >
          <TabIcon tab={dragged} />
          <span className="truncate">{dragged.title}</span>
        </div>
      ) : null}
      {autosave.error ? (
        <p role="alert" className="border-b px-2 py-1 text-xs text-destructive">
          {autosave.phase === "load"
            ? t("tabs.load_failed", { message: errorText(autosave.error) })
            : t("tabs.save_failed", { message: errorText(autosave.error) })}
        </p>
      ) : null}
      {unreadable > 0 ? (
        <div className="flex flex-wrap items-center gap-2 border-b px-2 py-1 text-xs text-muted-foreground">
          <p role="status">{t("tabs.unreadable", { count: unreadable })}</p>
          <Button type="button" size="xs" variant="outline" onClick={() => setAskDiscard(true)}>
            {t("tabs.discard_unreadable.action")}
          </Button>
        </div>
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
          {/* An error in one tab stays in that tab. */}
          <TabIdContext.Provider value={tab.id}>
            <TabErrorBoundary tabId={tab.id}>
              <TabContent tab={tab} active={tab.id === activeId} />
            </TabErrorBoundary>
          </TabIdContext.Provider>
        </div>
      ))}
      <ConfirmDialog
        open={closeMany !== null}
        title={t("tabs.close_many.title", { count: closeMany?.count ?? 0 })}
        description={[
          t("tabs.close_many.description", { count: closeMany?.atRisk ?? 0 }),
          closeMany?.recovery ? t("tabs.close_many.recovery", { count: closeMany.recovery }) : "",
        ].join(" ")}
        confirmLabel={t("tabs.close_many.confirm")}
        pending={false}
        error={null}
        onConfirm={() => {
          closeMany?.run();
          setCloseMany(null);
        }}
        onOpenChange={(open) => {
          if (!open) setCloseMany(null);
        }}
      />
      <ConfirmDialog
        open={askDiscard}
        title={t("tabs.discard_unreadable.title", { count: unreadable })}
        description={t("tabs.discard_unreadable.description")}
        confirmLabel={t("tabs.discard_unreadable.confirm")}
        pending={false}
        error={null}
        onConfirm={() => {
          setAskDiscard(false);
          // No tab changed, so autosave does not notice: save here.
          useTabs.setState({ unreadable: [] });
          scheduleSave();
          void flushTabs();
        }}
        onOpenChange={setAskDiscard}
      />
      <ConfirmDialog
        open={closing !== null}
        title={t("tabs.close_recovery.title")}
        description={t("tabs.close_recovery.description")}
        confirmLabel={t("tabs.close_recovery.confirm")}
        pending={false}
        error={null}
        onConfirm={() => {
          if (closing) useTabs.getState().close(closing, true);
        }}
        onOpenChange={(open) => {
          if (!open) useTabs.setState({ closing: null });
        }}
      />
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
    case "redis":
      return <RedisTab tab={tab} />;
    case "mongo_collection":
      return <MongoCollectionTab tab={tab} />;
    case "mongo_query":
      return <MongoQueryTab tab={tab} />;
    case "table_design":
      return <TableDesignTab tab={tab} active={active} />;
    case "object_edit":
      return <ObjectEditorTab tab={tab} active={active} />;
  }
}

/** The icon of what a tab shows (none for SQL editors). */
function TabIcon({ tab }: { tab: Tab }) {
  switch (tab.kind) {
    case "table":
      return <ObjectKindIcon kind="Table" className="size-3.5" />;
    case "ddl":
      return tab.object ? <ObjectKindIcon kind={tab.object.kind} className="size-3.5" /> : null;
    case "redis": {
      const { icon: Icon, className } = objectKindIcon("Database");
      return <Icon aria-hidden data-tab-kind="redis" className={cn("size-3.5 shrink-0", className)} />;
    }
    case "mongo_collection":
      return <CollectionKindIcon kind="collection" className="size-3.5" />;
    case "mongo_query":
      return <Braces aria-hidden data-tab-kind="mongo_query" className="size-3.5 shrink-0 text-blue-600 dark:text-blue-400" />;
    case "table_design":
      return <ObjectKindIcon kind="Table" className="size-3.5" />;
    case "object_edit":
      return tab.objectEdit ? <ObjectKindIcon kind={tab.objectEdit.edit.kind} className="size-3.5" /> : null;
    case "sql":
      return null;
  }
}

interface TabButtonProps {
  tab: Tab;
  active: boolean;
  index: number;
  count: number;
  /** This tab is being dragged. */
  dragging: boolean;
  /** Draws the drop position of the dragged tab before or after this tab. */
  dropMarker: "before" | "after" | null;
  onPointerDown: (e: ReactPointerEvent<HTMLElement>) => void;
  /** Closes tabs `ids` with `run` (the host asks first when one of them would lose work). */
  onCloseMany: (ids: string[], run: () => void) => void;
}

function TabButton({ tab, active, index, count, dragging, dropMarker, onPointerDown, onCloseMany }: TabButtonProps) {
  const { t } = useTranslation();
  const connection = useConnections().data?.find((c) => c.config.id === tab.connId);
  const env = connection ? envStyles(connection.config.environment) : null;
  const close = () => useTabs.getState().close(tab.id);
  /** Some of the tab ids, picked from all of them in strip order. */
  const tabIds = (pick: (ids: string[]) => string[]) => pick(useTabs.getState().tabs.map((other) => other.id));
  const label = connection ? t("tabs.label", { title: tab.title, connection: connection.config.name }) : tab.title;
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <div
          data-tab-id={tab.id}
          // The environment colour is only the top bar: strong on the active tab,
          // faded on the others. The active tab is also the only white one, with
          // bold text, so it stands out from the grey inactive tabs.
          className={cn(
            "group relative flex h-8 max-w-60 shrink-0 items-center gap-1 rounded-t-md border border-b-0 pr-1 pl-2 text-xs transition-colors",
            active
              ? cn("border-x-border border-t-[3px] bg-background font-semibold text-foreground shadow-sm", env?.tabTop ?? "border-t-primary")
              : cn(
                  "border-x-transparent border-t-2 bg-muted text-muted-foreground hover:bg-muted/60 hover:text-foreground",
                  env?.tabTopMuted ?? "border-t-transparent",
                ),
            dragging && "border-dashed border-blue-400 opacity-40",
          )}
          onPointerDown={onPointerDown}
          onAuxClick={(e) => {
            if (e.button === 1) close();
          }}
        >
          {dropMarker ? (
            <span
              aria-hidden
              data-testid="tab-drop-marker"
              className={cn(
                "pointer-events-none absolute -inset-y-0.5 z-10 w-1 rounded-full bg-blue-500 shadow-[0_0_0_2px_rgb(59_130_246/0.35)]",
                dropMarker === "before" ? "-left-1" : "-right-1",
              )}
            />
          ) : null}
      <TabIcon tab={tab} />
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
        data-no-drag
        aria-label={t("tabs.close", { title: tab.title })}
        title={t("tabs.close", { title: tab.title })}
        className="rounded-sm p-0.5 opacity-60 hover:bg-accent hover:opacity-100"
        onClick={close}
      >
        <X className="size-3" />
      </button>
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <ContextMenuItem onSelect={close}>{t("tabs.menu.close")}</ContextMenuItem>
        <ContextMenuItem
          disabled={count < 2}
          onSelect={() => onCloseMany(tabIds((ids) => ids.filter((id) => id !== tab.id)), () => useTabs.getState().closeOthers(tab.id))}
        >
          {t("tabs.menu.close_others")}
        </ContextMenuItem>
        <ContextMenuItem
          disabled={index === count - 1}
          onSelect={() => onCloseMany(tabIds((ids) => ids.slice(index + 1)), () => useTabs.getState().closeToRight(tab.id))}
        >
          {t("tabs.menu.close_right")}
        </ContextMenuItem>
        <ContextMenuItem
          disabled={index === 0}
          onSelect={() => onCloseMany(tabIds((ids) => ids.slice(0, index)), () => useTabs.getState().closeToLeft(tab.id))}
        >
          {t("tabs.menu.close_left")}
        </ContextMenuItem>
        <ContextMenuSeparator />
        <ContextMenuItem onSelect={() => onCloseMany(tabIds((ids) => ids), () => useTabs.getState().closeAll())}>
          {t("tabs.menu.close_all")}
        </ContextMenuItem>
      </ContextMenuContent>
    </ContextMenu>
  );
}
