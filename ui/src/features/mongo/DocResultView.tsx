import { save } from "@tauri-apps/plugin-dialog";
import { ChevronLeft, ChevronRight, Download, X } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button, buttonVariants } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import {
  commands,
  type ConnectionView_Serialize,
  type DocResultView_Serialize,
  type DocTarget,
  type DocWrite_Deserialize,
  type DocWriteSummary_Serialize,
  type ExportFormat,
} from "@/ipc/bindings";
import { call, IpcErrorException, useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { DocGrid } from "./DocGrid";
import { type DocumentRequest, DocumentDialog, errorCode, useMongoWrite, type WriteResult } from "./DocumentDialog";
import { JsonTree } from "./JsonTree";

/** Moving between pages of a result. */
export interface DocPager {
  /** 1-based position of the page's first document among all pages (`to` < `from` when the page is empty). */
  from: number;
  to: number;
  canPrev: boolean;
  canNext: boolean;
  onPrev: () => void;
  onNext: () => void;
}

/** What writes from the result need; without it the result is only viewed. */
export interface DocWrites {
  connection: ConnectionView_Serialize;
  connId: string;
  target: DocTarget;
  /** Reads the shown page again (after a write). */
  reload: () => void;
}

/** Errors after which the shown documents may be stale: say so and read the page again (never retry). */
const RELOAD_CODES = new Set(["mongo.document_not_editable", "mongo.id_changed", "edit.affected_rows_mismatch"]);

/**
 * A `mongo.document_not_editable` that names why (`duplicate_keys`,
 * `not_round_trippable`: its text cannot write it back byte for byte) has
 * its own sentence; without a reason it is the wrapper-shaped case.
 */
function hasReason(error: unknown): boolean {
  return error instanceof IpcErrorException && Boolean(error.error.params.reason);
}

type Notice = { tone: "info" | "error"; text: string };

/**
 * A find or aggregate result: a table (`DocGrid`) or JSON tree view, the
 * pager, why it cannot be edited (`read_only_reason`, worded by the error
 * mapping), export (JSON / CSV of the buffered documents) and, when
 * `writes` is given and the result has no `read_only_reason`, insert, edit
 * (one selected document) and delete (the selected ones).
 *
 * Inserts and edits are reviewed in their dialog, then sent through the
 * safety gate; a delete shows only the gate's confirmation (always asked).
 * After a write the page is read again; `mongo.document_not_editable`,
 * `mongo.id_changed` and `edit.affected_rows_mismatch` are shown and the
 * page is read again, never retried.
 *
 * What is drawn from the documents (grid, tree, selection, export status)
 * is made again for each result (`result_id`); the view mode and the last
 * write's outcome carry over.
 */
export function DocResultView({
  view,
  rowOffset,
  pager,
  busy,
  writes,
  exportName,
  exportPageOnly = false,
}: {
  view: DocResultView_Serialize;
  /** Buffer index of the page's first document (0 for a collection page). */
  rowOffset: number;
  pager: DocPager | null;
  /** A page is being read: the pager waits. */
  busy: boolean;
  writes: DocWrites | null;
  /** The default export file name, without extension. */
  exportName: string;
  /** The result holds only the shown page (a collection tab): export says it writes this page. */
  exportPageOnly?: boolean;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  // Kept across results: the view, the outcome of the last write (shown after the reload it causes) and an open dialog.
  const [mode, setMode] = useState<ViewMode>("table");
  const [notice, setNotice] = useState<Notice | null>(null);
  const [dialog, setDialog] = useState<DocumentRequest | null>(null);
  const editable = writes !== null && !view.read_only_reason;

  const gated = useMongoWrite(
    writes?.connection ?? PLACEHOLDER_CONNECTION,
    writes?.connId ?? "",
    writes?.target ?? { database: "", collection: "" },
  );

  const summaryText = (s: DocWriteSummary_Serialize): string => {
    const r = s.result;
    const main =
      r.t === "inserted"
        ? t("mongo.write.inserted", { count: r.v.count })
        : r.t === "deleted"
          ? t("mongo.write.deleted", { count: r.v.count })
          : t("mongo.write.saved");
    return [main, ...s.warnings.map((w) => errorText(w))].join(" ");
  };

  const runWrite = async (op: DocWrite_Deserialize): Promise<WriteResult> => {
    if (!writes || !editable) return { kind: "cancelled" };
    setNotice(null);
    try {
      const summary = await gated(op);
      if (summary === null) return { kind: "cancelled" };
      setNotice({ tone: summary.warnings.length > 0 ? "error" : "info", text: summaryText(summary) });
      writes.reload();
      return { kind: "done" };
    } catch (error) {
      const code = errorCode(error);
      if (code === null || !RELOAD_CODES.has(code)) return { kind: "error", error };
      setNotice({
        tone: "error",
        text:
          code !== "mongo.document_not_editable"
            ? `${errorText(error)} ${t("mongo.write.reloaded")}`
            : hasReason(error)
              ? errorText(error)
              : t("mongo.doc.not_editable_as_text"),
      });
      writes.reload();
      return { kind: "done" };
    }
  };

  return (
    <>
      {/*
        Everything drawn from the documents (the selection, open cells) is made again for each result and each
        page of it: a query tab pages within one result, and a selection holds indexes into the page shown.
      */}
      <ResultBody
        key={`${view.result_id}:${rowOffset}`}
        view={view}
        rowOffset={rowOffset}
        pager={pager}
        busy={busy}
        writes={writes}
        editable={editable}
        exportName={exportName}
        exportPageOnly={exportPageOnly}
        mode={mode}
        onMode={setMode}
        notice={notice}
        onNotice={setNotice}
        onWrite={runWrite}
        onDialog={setDialog}
      />
      {dialog && writes && editable ? (
        <DocumentDialog
          request={dialog}
          connId={writes.connId}
          target={writes.target}
          resultId={view.result_id}
          onWrite={runWrite}
          onClose={() => setDialog(null)}
        />
      ) : null}
    </>
  );
}

type ViewMode = "table" | "json";

/** One page of a result: its toolbar, notes and documents; its selection belongs to that page. */
function ResultBody({
  view,
  rowOffset,
  pager,
  busy,
  writes,
  editable,
  exportName,
  exportPageOnly,
  mode,
  onMode: setMode,
  notice,
  onNotice: setNotice,
  onWrite: runWrite,
  onDialog: setDialog,
}: {
  view: DocResultView_Serialize;
  rowOffset: number;
  pager: DocPager | null;
  busy: boolean;
  writes: DocWrites | null;
  editable: boolean;
  exportName: string;
  exportPageOnly: boolean;
  mode: ViewMode;
  onMode: (mode: ViewMode) => void;
  notice: Notice | null;
  onNotice: (notice: Notice | null) => void;
  onWrite: (op: DocWrite_Deserialize) => Promise<WriteResult>;
  onDialog: (request: DocumentRequest) => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [selected, setSelected] = useState<number[]>([]);
  const reason = view.read_only_reason ? errorText({ code: view.read_only_reason, params: {}, detail: null }) : null;

  const deleteSelected = async () => {
    const ids = selected.map((i) => view.page.rows[i]?.id ?? null);
    if (ids.length === 0 || ids.some((id) => id === null)) return;
    const result = await runWrite({ t: "delete_by_ids", v: { ids: ids as string[] } });
    if (result.kind === "error") setNotice({ tone: "error", text: errorText(result.error) });
  };

  const firstSelected = selected.length === 1 ? view.page.rows[selected[0]!] : undefined;

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex flex-wrap items-center gap-1 border-b px-2 py-1 text-xs">
        <div role="group" aria-label={t("mongo.result.view")} className="flex">
          <ViewButton active={mode === "table"} onClick={() => setMode("table")}>
            {t("mongo.result.table")}
          </ViewButton>
          <ViewButton active={mode === "json"} onClick={() => setMode("json")}>
            {t("mongo.result.json")}
          </ViewButton>
        </div>
        {editable ? (
          <>
            <Button type="button" variant="ghost" size="sm" className="h-6 px-2 text-xs" onClick={() => setDialog({ kind: "insert" })}>
              {t("mongo.doc.insert")}
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-6 px-2 text-xs"
              disabled={!firstSelected || firstSelected.id === null}
              onClick={() => {
                if (firstSelected?.id) setDialog({ kind: "edit", index: rowOffset + selected[0]!, id: firstSelected.id });
              }}
            >
              {t("mongo.doc.edit")}
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-6 px-2 text-xs"
              disabled={selected.length === 0}
              onClick={() => void deleteSelected()}
            >
              {t("mongo.doc.delete")}
            </Button>
          </>
        ) : null}
        <DocExportMenu resultId={view.result_id} baseName={exportName} pageOnly={exportPageOnly} />
        <span className="ml-auto flex items-center gap-1 text-muted-foreground">
          {pager ? (
            <>
              <span>{pager.to >= pager.from ? t("mongo.result.range", { from: pager.from, to: pager.to }) : t("mongo.result.empty")}</span>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="size-6"
                aria-label={t("mongo.result.previous")}
                disabled={busy || !pager.canPrev}
                onClick={pager.onPrev}
              >
                <ChevronLeft className="size-3.5" aria-hidden />
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                className="size-6"
                aria-label={t("mongo.result.next")}
                disabled={busy || !pager.canNext}
                onClick={pager.onNext}
              >
                <ChevronRight className="size-3.5" aria-hidden />
              </Button>
            </>
          ) : null}
          <span>{t("mongo.result.elapsed", { ms: view.elapsed_ms })}</span>
        </span>
      </div>
      {reason ? (
        <p role="note" className="border-b bg-amber-50 px-2 py-1 text-xs text-amber-900 dark:bg-amber-950 dark:text-amber-200">
          {reason}
        </p>
      ) : null}
      {view.truncated ? <p className="border-b px-2 py-1 text-xs text-muted-foreground">{t("mongo.result.truncated")}</p> : null}
      {notice ? (
        <div
          role={notice.tone === "error" ? "alert" : "status"}
          className={cn("flex items-center gap-2 border-b px-2 py-1 text-xs", notice.tone === "error" ? "text-destructive" : "text-muted-foreground")}
        >
          <span className="flex-1">{notice.text}</span>
          <button type="button" aria-label={t("common.close")} onClick={() => setNotice(null)}>
            <X className="size-3" aria-hidden />
          </button>
        </div>
      ) : null}
      <div className="min-h-0 flex-1">
        {mode === "table" ? (
          <DocGrid
            page={view.page}
            resultId={view.result_id}
            rowOffset={rowOffset}
            target={writes?.target ?? { database: "", collection: "" }}
            editable={editable}
            selected={selected}
            onSelectedChange={setSelected}
            onWrite={runWrite}
            label={t("mongo.result.documents")}
          />
        ) : (
          <JsonTree page={view.page} resultId={view.result_id} rowOffset={rowOffset} selected={selected} onSelectedChange={setSelected} />
        )}
      </div>
    </div>
  );
}


/** Stands in for the connection when the result is not written to (no call is ever made with it). */
export const PLACEHOLDER_CONNECTION: ConnectionView_Serialize = {
  config: {
    id: "",
    name: "",
    kind: "Mongo",
    group_id: null,
    environment: "Prod",
    read_only: true,
    endpoint: { Tcp: { host: "", port: 0 } },
    auth: { username: null, method: "Password" },
    default_database: null,
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: false, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
};

function ViewButton({ active, onClick, children }: { active: boolean; onClick: () => void; children: string }) {
  return (
    <button
      type="button"
      aria-pressed={active}
      onClick={onClick}
      className={cn("rounded px-2 py-0.5", active ? "bg-accent font-medium text-accent-foreground" : "text-muted-foreground hover:bg-muted")}
    >
      {children}
    </button>
  );
}

type ExportStatus = { kind: "idle" } | { kind: "running" } | { kind: "done"; rows: number; truncated: boolean } | { kind: "error"; error: unknown };

/**
 * Export of the result's buffered documents: JSON (canonical Extended JSON,
 * lossless) or CSV, to the file chosen in the save dialog (`mongo_export`).
 * With `pageOnly` (a collection tab, whose result is the shown page) the
 * menu and the status say it is this page.
 */
function DocExportMenu({ resultId, baseName, pageOnly }: { resultId: string; baseName: string; pageOnly: boolean }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const [status, setStatus] = useState<ExportStatus>({ kind: "idle" });

  const run = async (format: ExportFormat) => {
    const ext = format === "csv" ? "csv" : "json";
    const path = await save({
      defaultPath: `${baseName}.${ext}`,
      filters: [{ name: format === "csv" ? t("mongo.export.csv_filter") : t("mongo.export.json_filter"), extensions: [ext] }],
    });
    if (!path) return;
    setStatus({ kind: "running" });
    try {
      const summary = await call(commands.mongoExport(resultId, format, path));
      setStatus({ kind: "done", rows: summary.rows, truncated: summary.warnings.some((w) => w.code === "export.result_truncated") });
    } catch (error) {
      setStatus({ kind: "error", error });
    }
  };

  return (
    <span className="flex items-center gap-2">
      <DropdownMenu>
        <DropdownMenuTrigger
          className={buttonVariants({ variant: "ghost", size: "sm", className: "h-6 px-2 text-xs" })}
          disabled={status.kind === "running"}
        >
          <Download className="size-3" aria-hidden />
          {t("mongo.export.button")}
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start">
          <DropdownMenuItem onSelect={() => void run("json")}>{t(pageOnly ? "mongo.export.json_page" : "mongo.export.json")}</DropdownMenuItem>
          <DropdownMenuItem onSelect={() => void run("csv")}>{t(pageOnly ? "mongo.export.csv_page" : "mongo.export.csv")}</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      {status.kind === "running" ? <span className="text-muted-foreground">{t("mongo.export.running")}</span> : null}
      {status.kind === "done" ? (
        <span role="status" className="text-muted-foreground">
          {t(pageOnly ? "mongo.export.done_page" : "mongo.export.done", { count: status.rows })}
          {status.truncated ? ` · ${t("mongo.export.truncated")}` : null}
        </span>
      ) : null}
      {status.kind === "error" ? (
        <span role="alert" className="text-destructive">
          {errorText(status.error)}
        </span>
      ) : null}
    </span>
  );
}
