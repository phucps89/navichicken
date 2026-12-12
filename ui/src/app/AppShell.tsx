import { GitCompareArrows, Copy, Plus, Settings, SquareTerminal } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Group, Panel, Separator } from "react-resizable-panels";
import { Button } from "@/components/ui/button";
import { ConnectionTree } from "@/features/connections/ConnectionTree";
import { useConnectionsUi } from "@/features/connections/connectionsStore";
import { ProfileSwitcher } from "@/features/profile/ProfileSwitcher";
import { useActiveProfileId } from "@/features/profile/queries";
import { useUiStore } from "@/stores/ui";
import { StatusBar } from "./StatusBar";

/** Main window layout (spec §14.2): toolbar, connection tree | tab area, status bar. */
export function AppShell() {
  return (
    <div className="flex h-full flex-col">
      <Toolbar />
      <Group orientation="horizontal" className="min-h-0 flex-1">
        <Panel id="tree" defaultSize="22" minSize="12" maxSize="50">
          <ConnectionTree />
        </Panel>
        <Separator className="w-px bg-border transition-colors hover:bg-ring data-[separator=active]:bg-ring" />
        <Panel id="tabs" minSize="30">
          <TabArea />
        </Panel>
      </Group>
      <StatusBar />
    </div>
  );
}

function Toolbar() {
  const { t } = useTranslation();
  const openSettings = useUiStore((s) => s.setSettingsOpen);
  const openForm = useConnectionsUi((s) => s.openForm);
  const profileOpen = useActiveProfileId() !== null;
  // Query, compare and clone actions arrive with later tasks.
  return (
    <header role="toolbar" aria-label={t("toolbar.label")} className="flex items-center gap-1 border-b px-2 py-1.5">
      <ProfileSwitcher />
      <Button variant="ghost" size="sm" disabled={!profileOpen} onClick={() => openForm({ mode: "new", groupId: null })}>
        <Plus />
        {t("toolbar.new_connection")}
      </Button>
      <Button variant="ghost" size="sm" disabled>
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

function TabArea() {
  const { t } = useTranslation();
  return (
    <main aria-label={t("tabs.title")} className="flex h-full flex-col">
      <div role="tablist" aria-label={t("tabs.title")} className="h-9 shrink-0 border-b" />
      <div className="flex flex-1 items-center justify-center p-6 text-center text-muted-foreground">
        {t("tabs.empty")}
      </div>
    </main>
  );
}
