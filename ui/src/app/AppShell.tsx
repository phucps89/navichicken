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
import { useAutosaveTabs } from "@/features/sql-editor/useAutosaveTabs";
import type { ConnectionView_Serialize } from "@/ipc/bindings";
import { useUiStore } from "@/stores/ui";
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

const isMac = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);

/** ⌘/Ctrl+T new query tab, ⌘/Ctrl+W close the tab, ⌘/Ctrl+P find an object. */
function useGlobalShortcuts() {
  const { t } = useTranslation();
  const connections = useConnections().data;
  const profileOpen = useActiveProfileId() !== null;
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const mod = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
      if (!mod || e.altKey || e.shiftKey || !profileOpen) return;
      // A dialog is open: the shortcuts would act on the tabs behind it.
      if (document.querySelector('[role="dialog"], [role="alertdialog"]')) return;
      const key = e.key.toLowerCase();
      if (key === "t") {
        e.preventDefault();
        newQuery(t, connections);
      } else if (key === "w") {
        e.preventDefault();
        const { activeId, close } = useTabs.getState();
        if (activeId) close(activeId);
      } else if (key === "p") {
        e.preventDefault();
        useUiStore.getState().setQuickOpen(true);
      }
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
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
        title={t("toolbar.new_query_hint")}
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
