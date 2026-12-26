import { AlertDialog } from "radix-ui";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { type Tab, useTabs } from "@/app/tabsStore";
import { Button, buttonVariants } from "@/components/ui/button";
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
import { ConflictsPanel } from "./ConflictsPanel";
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
import { PreviewPanel } from "./PreviewPanel";
import { designRequest, usePreview } from "./queries";
import { SummaryBar } from "./SummaryBar";
import { typeSuggestions } from "./typeSuggestions";
import { useApplyDesign } from "./useApplyDesign";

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
  const applying = useApplyDesign(tab, connection, preview.data);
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
  const { notice } = applying;
  // The preview read the table under another fingerprint: it changed on the server (or was dropped).
  const changedOnServer =
    notice?.kind === "changed_on_server" || (!isNew && preview.data !== undefined && preview.data.server_fingerprint !== design.fingerprint);
  // An unknown log (an apply in flight or with an unknown outcome, a swap that may have run): reload first.
  const logUnknown = design.applied === null;
  const canApply =
    !readOnly &&
    enabled &&
    !applying.busy &&
    !applying.swapOpen &&
    !logUnknown &&
    !changedOnServer &&
    preview.data?.issues.length === 0;
  const close = () => useTabs.getState().close(tab.id);
  // Shown on the tab and in the preview while the next apply may lock the table.
  const lockOn =
    design.lockMode === "allow_locking" ? (
      <Banner disabled={applying.busy} text={t("table_design.lock_on")} actions={[[t("table_design.back_to_safe"), applying.backToSafe]]} />
    ) : null;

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
      <div className="grid gap-1 px-2 text-xs empty:hidden">
        {applying.unsaved ? <p className="text-destructive">{t("table_design.unsaved_before_apply")}</p> : null}
        {applying.partial ? <p className="font-medium text-amber-700">{t("table_design.partially_applied", applying.partial)}</p> : null}
        {lockOn}
        {notice?.kind === "error" ? <p className="text-destructive">{errorText(notice.error)}</p> : null}
        {notice?.kind === "retry_with_lock" ? (
          <Banner
            disabled={applying.busy}
            text={errorText(notice.error)}
            actions={[[t("table_design.run_again_with_lock"), () => void applying.retryWithLock()]]}
          />
        ) : null}
        {logUnknown && !applying.busy && !applying.swapOpen && !changedOnServer ? (
          <Banner
            disabled={!enabled}
            text={t("table_design.log_unknown")}
            actions={[[t("table_design.reload"), () => void applying.reload()]]}
          />
        ) : null}
        {changedOnServer ? (
          <Banner
            disabled={applying.busy}
            text={t("table_design.changed_on_server")}
            actions={[[t("table_design.reload"), () => void applying.reload()]]}
          />
        ) : null}
        {notice?.kind === "table_gone" ? (
          <Banner
            text={t("table_design.table_gone")}
            actions={[
              [t("common.close"), close],
              [t("table_design.keep_as_new"), applying.keepAsNew],
            ]}
          />
        ) : null}
        {tab.designStale ? (
          <Banner
            disabled={applying.busy}
            text={t(`table_design.stale_${tab.designStale}`)}
            actions={[
              [
                t("table_design.reload"),
                () => {
                  useTabs.getState().update(tab.id, { designStale: undefined });
                  void applying.reload();
                },
              ],
              [t("common.close"), close],
            ]}
          />
        ) : null}
      </div>
      <div className="px-2">
        <ConflictsPanel
          conflicts={applying.conflicts}
          onUseMine={applying.takeMine}
          onDismiss={applying.dismiss}
          onKeepPending={applying.keepPending}
          onDropSwap={applying.dropSwap}
        />
      </div>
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
        <TabsContent value="ddl" className="min-h-0 overflow-auto">
          {lockOn}
          {preview.data ? (
            preview.data.issues.length > 0 ? (
              <p className="p-2 text-sm text-destructive">{t("errors.ddl.validation_failed", { count: preview.data.issues.length })}</p>
            ) : (
              <PreviewPanel
                statements={preview.data.statements}
                connId={connId}
                database={design.table.database}
                refused={applying.refused}
                canApply={canApply}
                onApply={() => void applying.apply()}
              />
            )
          ) : (
            <p className="p-2 text-sm text-muted-foreground">
              {preview.error ? errorText(preview.error) : t("table_design.summary_updating")}
            </p>
          )}
        </TabsContent>
      </Tabs>
      {applying.lockStatements ? (
        <LockDialog statements={applying.lockStatements.map((st) => st.sql)} onRun={applying.runWithLock} onCancel={applying.cancelLock} />
      ) : null}
      <div className="flex flex-wrap items-center justify-between gap-2 border-t px-2 py-1">
        <SummaryBar preview={preview} />
        {applying.busy ? <span className="text-xs font-medium">{t("table_design.applying")}</span> : null}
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

/** A notice with its buttons (label, action), disabled while the tab is busy. */
function Banner({ text, actions, disabled = false }: { text: string; actions: [string, () => void][]; disabled?: boolean }) {
  return (
    <div className="flex flex-wrap items-center gap-2 rounded border border-amber-500 px-2 py-1">
      <span className="flex-1">{text}</span>
      {actions.map(([label, onClick]) => (
        <Button key={label} type="button" size="sm" variant="outline" disabled={disabled} onClick={onClick}>
          {label}
        </Button>
      ))}
    </div>
  );
}

/** `ddl.lock_required`: the statements that lock or rewrite the table, and "Run with lock". */
function LockDialog({ statements, onRun, onCancel }: { statements: string[]; onRun: () => void; onCancel: () => void }) {
  const { t } = useTranslation();
  return (
    <AlertDialog.Root
      open
      onOpenChange={(open) => {
        if (!open) onCancel();
      }}
    >
      <AlertDialog.Portal>
        <AlertDialog.Overlay className="fixed inset-0 z-50 bg-black/50" />
        <AlertDialog.Content className="fixed top-[50%] left-[50%] z-50 grid max-h-[calc(100%-2rem)] w-full max-w-[calc(100%-2rem)] translate-x-[-50%] translate-y-[-50%] gap-4 overflow-auto rounded-lg border bg-background p-6 shadow-lg outline-none sm:max-w-2xl">
          <AlertDialog.Title className="text-lg leading-none font-semibold">{t("table_design.lock_required")}</AlertDialog.Title>
          <AlertDialog.Description className="text-sm text-muted-foreground">
            {t("table_design.lock_required_description")}
          </AlertDialog.Description>
          <ul className="grid max-h-80 gap-2 overflow-auto">
            {statements.map((sql, i) => (
              <li key={i}>
                <pre className="rounded border px-2 py-1 font-mono text-xs break-all whitespace-pre-wrap">{sql}</pre>
              </li>
            ))}
          </ul>
          <div className="flex justify-end gap-2">
            <AlertDialog.Cancel className={buttonVariants({ variant: "outline" })}>{t("common.cancel")}</AlertDialog.Cancel>
            <Button type="button" onClick={onRun}>
              {t("table_design.run_with_lock")}
            </Button>
          </div>
        </AlertDialog.Content>
      </AlertDialog.Portal>
    </AlertDialog.Root>
  );
}
