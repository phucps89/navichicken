import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { type Tab, useTabs } from "@/app/tabsStore";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { ConnectionClosedBar, useConnectionUsable } from "@/features/connections/ConnectionClosed";
import { useConnections } from "@/features/connections/queries";
import { EnvBadge } from "@/features/safety/EnvBadge";
import { envStyles } from "@/features/safety/envStyles";
import type { Table_Serialize as Table } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { ChecksPanel } from "./ChecksPanel";
import { ColumnsGrid, PLACED_FIELDS } from "./ColumnsGrid";
import {
  followTableRename,
  issuesByElement,
  type RemovedElement,
  resetDraft,
  restoreElement,
  updateColumn,
} from "./designModel";
import type { TableDesignState } from "./designTabState";
import { ForeignKeysPanel } from "./ForeignKeysPanel";
import { IndexesPanel } from "./IndexesPanel";
import { OptionsPanel } from "./OptionsPanel";
import { designRequest, usePreview } from "./queries";
import { SummaryBar } from "./SummaryBar";
import { typeSuggestions } from "./typeSuggestions";

const SECTIONS = ["columns", "indexes", "foreign_keys", "checks", "options", "ddl"] as const;

/** The table designer. The draft lives in the tab, so autosave keeps it. */
export function TableDesignTab({ tab, active }: { tab: Tab; active: boolean }) {
  const { t } = useTranslation();
  const [section, setSection] = useState<string>("columns");
  const errorText = useErrorText();
  const nameOnFocus = useRef("");
  const connection = useConnections().data?.find((c) => c.config.id === tab.connId);
  const usable = useConnectionUsable(tab.connId);
  const design = tab.design;
  const preview = usePreview(tab.connId, design && active && usable ? designRequest(design) : null);
  if (!design) return null;

  const { draft, isNew } = design;
  const readOnly = connection?.config.read_only ?? false;
  const env = connection ? envStyles(connection.config.environment) : null;
  const issues = issuesByElement(preview.data?.issues ?? []);
  const name = isNew
    ? draft.table.name || t("table_design.new_tab_title")
    : `${design.table.schema ?? design.table.database}.${design.table.name}`;

  // Read from the store at call time: a blur commit and the click that caused it run before a re-render.
  const change = (edit: (state: TableDesignState) => TableDesignState): boolean => {
    const current = useTabs.getState().tabs.find((other) => other.id === tab.id)?.design;
    if (!current) return false;
    const next = edit(current);
    if (next === current) return false;
    useTabs.getState().update(tab.id, { design: next });
    return true;
  };
  const editDraft = (edit: (table: Table) => Table) =>
    change((state) => {
      const next = edit(state.draft);
      return next === state.draft ? state : { ...state, draft: next };
    });
  const restore = (kind: RemovedElement["kind"], id: string) => change((state) => restoreElement(state, kind, id));
  const panel = { design, locked: readOnly, issues, onEdit: editDraft, onRestore: restore, id: `design-${tab.id}` };
  const connId = tab.connId ?? "";
  const enabled = active && usable && tab.connId !== null;

  // No issue is dropped: whatever has no row in the shown section is listed above it.
  const rows = {
    indexes: draft.indexes,
    foreign_keys: draft.foreign_keys,
    checks: draft.checks,
  }[section as "indexes" | "foreign_keys" | "checks"];
  const unplaced = [...issues]
    .filter(([key]) => {
      const [element, field = ""] = key.split(":");
      if (section === "columns") return !(PLACED_FIELDS.includes(field) && draft.columns.some((c) => c.id === element));
      return !rows?.some((row) => row.id === element);
    })
    .flatMap(([, list]) => list);

  return (
    <div className="flex h-full flex-col">
      <div className={cn("flex items-center gap-2 border-t-2 border-b px-2 py-1 text-xs", env?.border)}>
        <h2 className="font-medium">{t("table_design.title", { name })}</h2>
        {connection ? <EnvBadge environment={connection.config.environment} /> : null}
      </div>
      <ConnectionClosedBar connId={tab.connId} />
      {readOnly ? (
        <p role="note" className="border-b bg-muted/40 px-2 py-1 text-xs text-destructive">
          {t("errors.safety.read_only_blocked")}
        </p>
      ) : null}
      {isNew ? (
        <label className="flex items-center gap-2 px-2 pt-2 text-xs">
          {t("table_design.table_name")}
          <Input
            className="h-7 max-w-80"
            value={draft.table.name}
            disabled={readOnly}
            onChange={(e) => editDraft((d) => ({ ...d, table: { ...d.table, name: e.target.value } }))}
            onFocus={() => (nameOnFocus.current = draft.table.name)}
            onBlur={() => editDraft((d) => followTableRename(d, nameOnFocus.current))}
          />
        </label>
      ) : null}
      <Tabs value={section} onValueChange={setSection} className="min-h-0 flex-1 p-2">
        <TabsList>
          {SECTIONS.map((s) => (
            <TabsTrigger key={s} value={s}>
              {t(`table_design.sub.${s}`)}
            </TabsTrigger>
          ))}
        </TabsList>
        {unplaced.length > 0 ? (
          <ul aria-label={t("table_design.issues")} className="text-xs text-destructive">
            {unplaced.map((issue, i) => (
              <li key={i}>{errorText({ ...issue, detail: null })}</li>
            ))}
          </ul>
        ) : null}
        {/* Stays mounted: switching sections must not drop a name still being typed. */}
        <TabsContent value="columns" forceMount hidden={section !== "columns"} className="min-h-0 overflow-auto">
          <ColumnsGrid
            id={`design-${tab.id}`}
            design={design}
            active={active}
            locked={readOnly}
            issues={issues}
            suggestions={connection ? typeSuggestions(connection.config.kind) : []}
            onEdit={editDraft}
            onDefault={(columnId, value, expression) =>
              change((state) => {
                const others = (state.expressionDefaults ?? []).filter((other) => other !== columnId);
                return {
                  ...state,
                  draft: updateColumn(state.draft, columnId, { default: value }),
                  // With a value, its kind says it; only an empty one needs remembering.
                  expressionDefaults: value === null && expression ? [...others, columnId] : others,
                };
              })
            }
            onRestore={(columnId) => restore("column", columnId)}
          />
        </TabsContent>
        <TabsContent value="indexes" className="min-h-0 overflow-auto">
          <IndexesPanel {...panel} />
        </TabsContent>
        <TabsContent value="foreign_keys" className="min-h-0 overflow-auto">
          <ForeignKeysPanel {...panel} connId={connId} enabled={enabled} />
        </TabsContent>
        <TabsContent value="checks" className="min-h-0 overflow-auto">
          <ChecksPanel {...panel} />
        </TabsContent>
        <TabsContent value="options" className="min-h-0 overflow-auto">
          <OptionsPanel
            {...panel}
            connId={connId}
            enabled={enabled}
            preview={preview}
            onConvert={(convertCharset) => change((state) => ({ ...state, convertCharset }))}
          />
        </TabsContent>
        <TabsContent value="ddl">
          <p className="p-6 text-center text-muted-foreground">{t("table_design.placeholder")}</p>
        </TabsContent>
      </Tabs>
      <div className="flex flex-wrap items-center justify-between gap-2 border-t px-2 py-1">
        <SummaryBar preview={preview} />
        <div className="ml-auto flex gap-2">
          <Button type="button" size="sm" variant="outline" onClick={() => change(resetDraft)}>
            {t("table_design.discard")}
          </Button>
          <Button type="button" size="sm" disabled={readOnly} onClick={() => setSection("ddl")}>
            {t("table_design.preview_apply")}
          </Button>
        </div>
      </div>
    </div>
  );
}
