import { GitCompareArrows, Copy, Plus, Settings, SquareTerminal } from "lucide-react";
import type { TFunction } from "i18next";
import { useEffect } from "react";
import { useTranslation } from "react-i18next";
import { Group, Panel, Separator } from "react-resizable-panels";
import { Button } from "@/components/ui/button";
import { ConnectionTree } from "@/features/connections/ConnectionTree";
import { useConnectionsUi } from "@/features/connections/connectionsStore";
import { useConnections } from "@/features/connections/queries";
import { useSessions } from "@/features/connections/sessionStore";
import { QuickOpen } from "@/features/explorer/QuickOpen";
import { ProfileSwitcher } from "@/features/profile/ProfileSwitcher";
import { useActiveProfileId } from "@/features/profile/queries";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { useAutosaveTabs } from "@/features/sql-editor/useAutosaveTabs";
import type { ConnectionView_Serialize } from "@/ipc/bindings";
import { handleShortcuts, isWebviewKey, shortcutLabel } from "@/lib/shortcuts";
import { useUiStore } from "@/stores/ui";
import { ShortcutsDialog } from "./ShortcutsDialog";
import { StatusBar } from "./StatusBar";
import { openQueryTab } from "./tabActions";
import { TabsHost } from "./TabsHost";
import { useTabs } from "./tabsStore";

/** Main window layout (spec §14.2): toolbar, connection tree | tab area, status bar. */
export function AppShell() {
  useAutosaveTabs();
  useGlobalShortcuts();
  return (
    <div className="flex h-full flex-col">
      <Toolbar />
      <Group orientation="horizontal" className="min-h-0 flex-1">
        <Panel id="tree" defaultSize="22" minSize="12" maxSize="50">
          <ConnectionTree />
        </Panel>
        <Separator className="w-px bg-border transition-colors hover:bg-ring data-[separator=active]:bg-ring" />
        <Panel id="tabs" minSize="30">
          <TabsHost />
        </Panel>
      </Group>
      <StatusBar />
      <QuickOpen />
      <ShortcutsDialog />
      <GatedCallHost />
    </div>
  );
}

/**
 * The connection a new query tab opens on: the active tab's connection,
 * else the connection opened last; `null` when none is open.
 */
function queryTarget(connections: ConnectionView_Serialize[] | undefined): { connId: string; database: string | null } | null {
  const { tabs, activeId } = useTabs.getState();
  const tab = tabs.find((t) => t.id === activeId);
  const open = useSessions.getState();
  const connId = tab?.connId && open.open[tab.connId] ? tab.connId : open.active;
  if (!connId) return null;
  const database =
    tab?.connId === connId && tab.database
      ? tab.database
      : (connections?.find((c) => c.config.id === connId)?.config.default_database ?? null);
  return { connId, database };
}

function newQuery(t: TFunction, connections: ConnectionView_Serialize[] | undefined) {
  const target = queryTarget(connections);
  if (target) openQueryTab(t, target.connId, target.database);
}

/**
 * App-wide shortcuts (see `SHORTCUTS`): new query tab, close the tab, find
 * an object, the shortcuts dialog. Also keeps ⌘/Ctrl+R, F5 and ⌘/Ctrl+S
 * from the webview (reload / save page) wherever focus is.
 */
function useGlobalShortcuts() {
  const { t } = useTranslation();
  const connections = useConnections().data;
  const profileOpen = useActiveProfileId() !== null;
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      // ⌘/ in the SQL editor toggles a comment (CodeMirror).
      const inEditor = e.target instanceof Element && e.target.closest(".cm-editor") !== null;
      handleShortcuts(e, {
        "global.shortcuts": inEditor ? undefined : () => useUiStore.getState().setShortcutsOpen(true),
        ...(profileOpen
          ? {
              "global.new_query": () => newQuery(t, connections),
              "global.close_tab": () => {
                const { activeId, close } = useTabs.getState();
                if (activeId) close(activeId);
              },
              "global.quick_open": () => useUiStore.getState().setQuickOpen(true),
            }
          : {}),
      });
    };
    // After every other handler (bubble phase): whatever was not handled
    // must still not reload or save the webview.
    const keepFromWebview = (e: KeyboardEvent) => {
      if (isWebviewKey(e)) e.preventDefault();
    };
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("keydown", keepFromWebview);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("keydown", keepFromWebview);
    };
  }, [t, connections, profileOpen]);
}

function Toolbar() {
  const { t } = useTranslation();
  const openSettings = useUiStore((s) => s.setSettingsOpen);
  const openForm = useConnectionsUi((s) => s.openForm);
  const profileOpen = useActiveProfileId() !== null;
  const connections = useConnections().data;
  const anyOpen = useSessions((s) => s.active !== null);
  // Compare and clone arrive with later tasks.
  return (
    <header role="toolbar" aria-label={t("toolbar.label")} className="flex items-center gap-1 border-b px-2 py-1.5">
      <ProfileSwitcher />
      <Button variant="ghost" size="sm" disabled={!profileOpen} onClick={() => openForm({ mode: "new", groupId: null })}>
        <Plus />
        {t("toolbar.new_connection")}
      </Button>
      <Button
        variant="ghost"
        size="sm"
        disabled={!profileOpen || !anyOpen}
        title={t("shortcuts.hint", { label: t("toolbar.new_query_hint"), keys: shortcutLabel("global.new_query") })}
        onClick={() => newQuery(t, connections)}
      >
        <SquareTerminal />
        {t("toolbar.new_query")}
      </Button>
      <Button variant="ghost" size="sm" disabled>
        <GitCompareArrows />
        {t("toolbar.compare")}
      </Button>
      <Button variant="ghost" size="sm" disabled>
        <Copy />
        {t("toolbar.clone")}
      </Button>
      <Button
        variant="ghost"
        size="icon"
        className="ml-auto"
        aria-label={t("toolbar.settings")}
        title={t("toolbar.settings")}
        onClick={() => openSettings(true)}
      >
        <Settings />
      </Button>
    </header>
  );
}
