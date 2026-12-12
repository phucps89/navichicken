import { ChevronDown, GitCompareArrows, Copy, Plus, Search, Settings, SquareTerminal } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Group, Panel, Separator } from "react-resizable-panels";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useUiStore } from "@/stores/ui";
import { StatusBar } from "./StatusBar";

/** Main window layout (spec §14.2): toolbar, connection tree | tab area, status bar. */
export function AppShell() {
  return (
    <div className="flex h-full flex-col">
      <Toolbar />
      <Group orientation="horizontal" className="min-h-0 flex-1">
        <Panel id="tree" defaultSize="22" minSize="12" maxSize="50">
          <ConnectionTreePanel />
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
  // Profile, connection, query, compare and clone actions arrive with later tasks.
  return (
    <header role="toolbar" aria-label={t("toolbar.label")} className="flex items-center gap-1 border-b px-2 py-1.5">
      <Button variant="outline" size="sm" disabled>
        {t("toolbar.profile", { name: t("toolbar.no_profile") })}
        <ChevronDown />
      </Button>
      <Button variant="ghost" size="sm" disabled>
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

function ConnectionTreePanel() {
  const { t } = useTranslation();
  return (
    <nav aria-label={t("tree.title")} className="flex h-full flex-col gap-2 bg-sidebar p-2">
      <div className="relative">
        <Search className="pointer-events-none absolute top-1/2 left-2 size-4 -translate-y-1/2 text-muted-foreground" />
        <Input className="h-8 pl-8" placeholder={t("tree.filter_placeholder")} aria-label={t("tree.filter_placeholder")} />
      </div>
      <p className="px-1 text-muted-foreground">{t("tree.empty")}</p>
    </nav>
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
