import { Compartment, EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { useQueryClient } from "@tanstack/react-query";
import { AlertDialog } from "radix-ui";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { openQueryTab } from "@/app/tabActions";
import { useTabGuard } from "@/app/tabGuards";
import { type Tab, useTabs } from "@/app/tabsStore";
import { ConfirmDialog } from "@/components/ConfirmDialog";
import { Button, buttonVariants } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { ConnectionClosedBar, useConnectionUsable } from "@/features/connections/ConnectionClosed";
import { useConnections } from "@/features/connections/queries";
import { explorerKeys } from "@/features/explorer/queries";
import { DdlLabels } from "@/features/safety/ConfirmDialog";
import { EnvBadge } from "@/features/safety/EnvBadge";
import { envStyles } from "@/features/safety/envStyles";
import { useGatedCall } from "@/features/safety/useGatedCall";
import { flushTabs, scheduleSave } from "@/features/sql-editor/autosave";
import { baseExtensions, sqlLanguage } from "@/features/sql-editor/editorSetup";
import {
  commands,
  type DataSourceKind,
  type IpcError_Serialize,
  type ObjectEdit_Serialize,
  type ObjectPreview_Serialize,
  type ObjectRef_Serialize,
} from "@/ipc/bindings";
import { call, IpcErrorException, useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { keepRecovery, type ObjectEditState } from "./objectEditState";
import { loadObjectState } from "./queries";

const codeOf = (e: unknown) =>
  e instanceof IpcErrorException ? e.error.code : (e as IpcError_Serialize | null | undefined)?.code;

/**
 * The editor of one view, routine or trigger. The text lives in the tab, so
 * autosave keeps it. Apply previews first, then sends exactly the previewed
 * edit through the safety gate. After a success the tab reads the object's
 * text and fingerprint again.
 */
export function ObjectEditorTab({ tab, active }: { tab: Tab; active: boolean }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const client = useQueryClient();
  const connection = useConnections().data?.find((c) => c.config.id === tab.connId);
  const usable = useConnectionUsable(tab.connId);
  const [busy, setBusy] = useState(false);
  const [previewed, setPreviewed] = useState<{ edit: ObjectEdit_Serialize; preview: ObjectPreview_Serialize } | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [warnings, setWarnings] = useState<IpcError_Serialize[]>([]);
  const [partial, setPartial] = useState<{ executed: number; total: number } | null>(null);
  const [recoveryOpen, setRecoveryOpen] = useState(false);
  // Applied, but not read again: the tab's fingerprint is out of date.
  const [unreloaded, setUnreloaded] = useState<ObjectRef_Serialize | null>(null);
  const [askReload, setAskReload] = useState(false);
  const [askDismiss, setAskDismiss] = useState(false);
  useTabGuard({ pendingEdits: busy });

  const gated = useGatedCall(
    (token: string | null, edit: ObjectEdit_Serialize) => call(commands.applyObjectDdl(tab.connId!, edit, token)),
    connection!,
  );

  const state = tab.objectEdit;
  if (!state) return null;
  const { edit } = state;
  const recovery = state.recovery ?? null;
  const connId = tab.connId;
  const readOnly = connection?.config.read_only ?? false;
  const env = connection ? envStyles(connection.config.environment) : null;
  const target = unreloaded ?? edit.original;
  const canApply =
    active && usable && connId !== null && connection !== undefined && !readOnly && !busy && !tab.designStale && !unreloaded && !recovery && edit.text.trim() !== "";

  // Read from the store at call time: these run across awaits.
  const current = () => useTabs.getState().tabs.find((other) => other.id === tab.id)?.objectEdit;
  const setText = (text: string) => {
    const now = current();
    if (now && now.edit.text !== text) {
      useTabs.getState().update(tab.id, { objectEdit: { ...now, edit: { ...now.edit, text } } });
    }
  };
  /** Changes the recovery state and saves the tabs now: a lost definition cannot wait for the debounce. */
  const store = async (patch: Pick<ObjectEditState, "recovery" | "applying">, id = tab.id) => {
    const now = useTabs.getState().tabs.find((other) => other.id === id)?.objectEdit;
    if (!now) return;
    const recovered = patch.recovery ? { recovery: keepRecovery(now.recovery, patch.recovery) } : {};
    useTabs.getState().update(id, { objectEdit: { ...now, ...patch, ...recovered } });
    scheduleSave();
    await flushTabs();
  };
  const editing = (object: ObjectRef_Serialize, next: ObjectEditState) => {
    const kept = current()?.recovery;
    useTabs.getState().update(tab.id, {
      // The server has exactly the lost definition again: nothing left to recover.
      objectEdit: { ...next, recovery: kept && kept.ddl !== next.loaded ? kept : undefined },
      title: t("object_editor.tab_title", { name: object.name }),
      designStale: undefined,
    });
  };

  const reload = async (object: ObjectRef_Serialize) => {
    setBusy(true);
    try {
      editing(object, await loadObjectState(connId!, object));
      setUnreloaded(null);
      setError(null);
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  };

  /**
   * Some statements ran and a later one failed: the tab takes the object's new
   * fingerprint (a new object switches to editing it). The text stays (the failed
   * statement is in it) and so does the error.
   */
  const adopt = async (object: ObjectRef_Serialize) => {
    try {
      const next = await loadObjectState(connId!, object);
      const text = current()?.edit.text ?? next.edit.text;
      editing(object, { ...next, edit: { ...next.edit, text } });
    } catch {
      setUnreloaded(object);
    }
  };

  const clear = () => {
    setError(null);
    setWarnings([]);
    setPartial(null);
  };

  const preview = async () => {
    clear();
    setBusy(true);
    try {
      setPreviewed({ edit, preview: await call(commands.previewObjectDdl(connId!, edit)) });
    } catch (e) {
      setError(e);
    } finally {
      setBusy(false);
    }
  };

  const apply = async () => {
    if (!previewed) return;
    setPreviewed(null);
    setBusy(true);
    const refreshTree = () => void client.invalidateQueries({ queryKey: explorerKeys.connection(connId!) });
    try {
      // A recreate only drops a text matching the fingerprint, i.e. `loaded`. Stored before the call.
      const marked = previewed.preview.recreates && current()?.loaded !== undefined;
      if (marked) await store({ applying: true });
      const settle = () => void (marked && store({ applying: false }));
      const report = await gated(previewed.edit).catch((e: unknown) => {
        settle();
        throw e;
      });
      const lost = report?.failure?.error.params.restored !== "true" ? report?.failure?.original_ddl : null;
      if (!lost) settle();
      if (!report) return;
      refreshTree();
      setWarnings(report.warnings);
      const { failure } = report;
      if (failure) {
        setError(failure.error);
        if (lost) {
          // The editor was closed meanwhile: it comes back, as this may be the only copy of the dropped object.
          const id = current() ? tab.id : useTabs.getState().open({ ...tab, designStale: undefined, objectEdit: state });
          const object = failure.error.params.object ?? previewed.preview.identity.name;
          void store({ applying: false, recovery: { ddl: lost, object } }, id);
          setRecoveryOpen(true);
          return;
        }
        if (failure.original_ddl === null && report.executed > 0) {
          setPartial({ executed: report.executed, total: report.total });
        }
      }
      const created = previewed.edit.original === null;
      const misplaced = report.warnings.some((w) => w.code === "ddl.object_not_where_expected");
      if (created && misplaced) return;
      const { identity } = previewed.preview;
      if (failure) {
        // Something ran, so the fingerprint is old. A new object's CREATE is the first statement to run
        // (Postgres rolls back all or none).
        if (report.executed > 0) await adopt(identity);
        return;
      }
      setUnreloaded(identity);
      await reload(identity);
    } catch (e) {
      refreshTree();
      setError(e);
    } finally {
      setBusy(false);
    }
  };

  const copyOriginal = () => void navigator.clipboard?.writeText(recovery?.ddl ?? "").catch(() => undefined);
  const openOriginal = () => {
    if (recovery && connId) openQueryTab(t, connId, edit.database, recovery.ddl);
  };

  const name = edit.original
    ? [edit.original.schema ?? edit.database, edit.original.name].join(".")
    : t("object_editor.new_tab_title");
  const changed = codeOf(error) === "ddl.object_changed_on_server";

  return (
    <div className="flex h-full flex-col">
      <div className={cn("flex items-center gap-2 border-t-2 border-b px-2 py-1 text-xs", env?.border)}>
        <h2 className="truncate font-medium">{t("object_editor.title", { kind: t(`explorer.kind_one.${edit.kind}`), name })}</h2>
        {connection ? <EnvBadge environment={connection.config.environment} /> : null}
        <Button type="button" size="sm" className="ml-auto" disabled={!canApply} onClick={() => void preview()}>
          {t("object_editor.apply")}
        </Button>
      </div>
      <ConnectionClosedBar connId={connId} />
      {readOnly ? (
        <p role="note" className="border-b bg-muted/40 px-2 py-1 text-xs text-destructive">
          {t("errors.safety.read_only_blocked")}
        </p>
      ) : null}
      <div className="grid max-h-40 gap-1 overflow-auto px-2 text-xs empty:hidden">
        {tab.designStale ? (
          <div className="flex flex-wrap items-center gap-2 rounded border border-amber-500 px-2 py-1">
            <span className="flex-1">{t("object_editor.stale_dropped")}</span>
            <Button type="button" size="sm" variant="outline" onClick={() => useTabs.getState().close(tab.id)}>
              {t("common.close")}
            </Button>
          </div>
        ) : null}
        {busy ? <p className="font-medium">{t("object_editor.working")}</p> : null}
        {error ? (
          <p role="alert" className="break-words text-destructive">
            {errorText(error)}
          </p>
        ) : null}
        {partial ? <p className="font-medium text-amber-700">{t("object_editor.partially_applied", partial)}</p> : null}
        {warnings.map((warning, i) => (
          <p key={i} role="status" className="text-amber-700">
            {errorText(warning)}
          </p>
        ))}
        {recovery ? (
          <div className="flex flex-wrap items-center gap-2 rounded border border-destructive px-2 py-1">
            <span className="flex-1">{t("object_editor.recovery_banner", { object: recovery.object })}</span>
            <Button type="button" size="sm" variant="outline" onClick={() => setRecoveryOpen(true)}>
              {t("object_editor.show_original")}
            </Button>
            <Button type="button" size="sm" variant="outline" onClick={copyOriginal}>
              {t("object_editor.copy")}
            </Button>
            <Button type="button" size="sm" variant="outline" onClick={openOriginal}>
              {t("object_editor.open_in_editor")}
            </Button>
            {target ? (
              <Button type="button" size="sm" variant="outline" disabled={busy || !usable} onClick={() => setAskReload(true)}>
                {t("object_editor.reload")}
              </Button>
            ) : null}
            <Button type="button" size="sm" variant="outline" onClick={() => setAskDismiss(true)}>
              {t("object_editor.dismiss")}
            </Button>
          </div>
        ) : null}
        {recovery ? <p className="text-destructive">{t("object_editor.apply_blocked_recovery")}</p> : null}
        {unreloaded && !busy ? <p className="text-amber-700">{t("object_editor.not_reloaded")}</p> : null}
        <div className="flex gap-2 empty:hidden">
          {target && !recovery && (changed || (unreloaded && !busy)) ? (
            <Button type="button" size="sm" variant="outline" disabled={busy || !usable} onClick={() => setAskReload(true)}>
              {t("object_editor.reload")}
            </Button>
          ) : null}
        </div>
      </div>
      <SqlText kind={connection?.config.kind} text={edit.text} readOnly={busy} onChange={setText} />

      <ConfirmDialog
        open={askReload}
        title={t("object_editor.reload_title")}
        description={t("object_editor.reload_description")}
        confirmLabel={t("object_editor.reload")}
        pending={busy}
        error={null}
        onConfirm={() => {
          setAskReload(false);
          if (target) void reload(target);
        }}
        onOpenChange={setAskReload}
      />

      <ConfirmDialog
        open={askDismiss}
        title={t("object_editor.dismiss_title")}
        description={t("object_editor.dismiss_description")}
        confirmLabel={t("object_editor.dismiss_confirm")}
        pending={false}
        error={null}
        onConfirm={() => {
          setAskDismiss(false);
          void store({ recovery: null });
        }}
        onOpenChange={setAskDismiss}
      />

      <Dialog
        open={previewed !== null}
        onOpenChange={(open) => {
          if (!open) setPreviewed(null);
        }}
      >
        <DialogContent className="max-h-[calc(100%-2rem)] overflow-auto sm:max-w-2xl">
          <DialogHeader>
            <DialogTitle>{t("object_editor.preview_title")}</DialogTitle>
            <DialogDescription>{t("object_editor.preview_description")}</DialogDescription>
          </DialogHeader>
          {previewed ? (
            <div className="grid min-w-0 gap-2 text-xs">
              {previewed.preview.recreates ? (
                <p className="font-medium text-destructive">{t("object_editor.recreates_warning")}</p>
              ) : null}
              {previewed.preview.probe !== null ? <p>{t("object_editor.probe_note", { object: previewed.preview.probe })}</p> : null}
              {previewed.preview.definer_check !== null ? (
                <p>{t("object_editor.definer_check", { definer: previewed.preview.definer_check })}</p>
              ) : null}
              <ol aria-label={t("object_editor.statements")} className="grid max-h-80 gap-2 overflow-auto">
                {previewed.preview.statements.map((statement, i) => (
                  <li key={i} className="rounded border px-2 py-1">
                    <pre className="font-mono break-all whitespace-pre-wrap">{statement.sql}</pre>
                    <DdlLabels ddl={statement} />
                  </li>
                ))}
              </ol>
            </div>
          ) : null}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => setPreviewed(null)}>
              {t("common.cancel")}
            </Button>
            <Button type="button" onClick={() => void apply()}>
              {t("object_editor.apply")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* An alert dialog: a click outside does not throw the definition away. */}
      <AlertDialog.Root open={recovery !== null && recoveryOpen} onOpenChange={setRecoveryOpen}>
        <AlertDialog.Portal>
          <AlertDialog.Overlay className="fixed inset-0 z-50 bg-black/50" />
          <AlertDialog.Content
            role="dialog"
            className="fixed top-[50%] left-[50%] z-50 grid max-h-[calc(100%-2rem)] w-full max-w-[calc(100%-2rem)] translate-x-[-50%] translate-y-[-50%] gap-4 overflow-auto rounded-lg border bg-background p-6 shadow-lg outline-none sm:max-w-2xl"
          >
            <AlertDialog.Title className="text-lg leading-none font-semibold">{t("object_editor.recreate_failed")}</AlertDialog.Title>
            <AlertDialog.Description className="text-sm break-words text-destructive">
              {codeOf(error) === "ddl.recreate_failed"
                ? errorText(error)
                : t("object_editor.recovery_banner", { object: recovery?.object })}
            </AlertDialog.Description>
            <pre className="max-h-80 overflow-auto rounded border px-2 py-1 font-mono text-xs break-all whitespace-pre-wrap">
              {recovery?.ddl}
            </pre>
            <div className="flex flex-wrap justify-end gap-2">
              <AlertDialog.Cancel className={buttonVariants({ variant: "outline" })}>{t("common.close")}</AlertDialog.Cancel>
              <Button type="button" variant="outline" onClick={copyOriginal}>
                {t("object_editor.copy")}
              </Button>
              <Button
                type="button"
                onClick={() => {
                  setRecoveryOpen(false);
                  openOriginal();
                }}
              >
                {t("object_editor.open_in_editor")}
              </Button>
            </div>
          </AlertDialog.Content>
        </AlertDialog.Portal>
      </AlertDialog.Root>
    </div>
  );
}

/** The SQL editor on `text`; a `text` that differs from the editor's (a reload) replaces it. */
function SqlText({
  kind,
  text,
  readOnly,
  onChange,
}: {
  kind: DataSourceKind | undefined;
  text: string;
  readOnly: boolean;
  onChange: (text: string) => void;
}) {
  const host = useRef<HTMLDivElement | null>(null);
  const view = useRef<EditorView | null>(null);
  const [locked] = useState(() => new Compartment());
  const latest = useRef({ text, onChange });
  useLayoutEffect(() => {
    latest.current = { text, onChange };
  });

  useEffect(() => {
    if (!host.current) return;
    const v = new EditorView({
      parent: host.current,
      state: EditorState.create({
        doc: latest.current.text,
        extensions: [
          ...baseExtensions(false),
          sqlLanguage(kind, {}),
          locked.of([]),
          EditorView.updateListener.of((update) => {
            if (update.docChanged) latest.current.onChange(update.state.doc.toString());
          }),
        ],
      }),
    });
    view.current = v;
    return () => {
      view.current = null;
      v.destroy();
    };
  }, [kind, locked]);

  useEffect(() => {
    const v = view.current;
    if (v && v.state.doc.toString() !== text) v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: text } });
  }, [text, kind]);

  useEffect(() => {
    view.current?.dispatch({ effects: locked.reconfigure(EditorState.readOnly.of(readOnly)) });
  }, [readOnly, kind, locked]);

  return <div ref={host} className="min-h-0 flex-1 overflow-hidden" />;
}
