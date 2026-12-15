import { Compartment, EditorSelection, EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { Check, ListChecks, Play, PlayCircle, RefreshCw, Save, Square, Undo2, WandSparkles } from "lucide-react";
import { useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Group, Panel, Separator } from "react-resizable-panels";
import { type Tab, useTabs } from "@/app/tabsStore";
import { Button } from "@/components/ui/button";
import { NativeSelect } from "@/components/ui/native-select";
import { useConnections, useOpenConnection } from "@/features/connections/queries";
import { useConnectionUsable } from "@/features/connections/ConnectionClosed";
import { databasesQuery, useDatabases } from "@/features/explorer/queries";
import { useSaveQueryFromTab } from "@/features/saved-queries/useSaveQueryFromTab";
import { ConfirmDialog } from "@/features/safety/ConfirmDialog";
import { EnvBadge } from "@/features/safety/EnvBadge";
import { envStyles } from "@/features/safety/envStyles";
import type { ConnectionView_Serialize, RunMode } from "@/ipc/bindings";
import { useTabGuard } from "@/app/tabGuards";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { buildSchemaMap, useCompletionSchema } from "./completion";
import {
  baseExtensions,
  type EditorActions,
  editorKeymap,
  formatEditor,
  runModeFor,
  sqlLanguage,
} from "./editorSetup";
import { ResultPanel } from "./ResultPanel";
import { useEditorSession } from "./useEditorSession";
import { useRunner } from "./useRunner";
import { focusOrWhenMenuCloses } from "@/lib/menuFocus";
import { dialogOpen, shortcutLabel } from "@/lib/shortcuts";

/**
 * A SQL editor tab: the bar (environment, connection, database, run/stop,
 * manual transaction), the CodeMirror editor and the result panel. Its
 * editor session lives as long as the tab (tabs stay mounted when hidden).
 */
export function SqlEditorTab({ tab, active }: { tab: Tab; active: boolean }) {
  const { t } = useTranslation();
  const connections = useConnections();
  const connection = connections.data?.find((c) => c.config.id === tab.connId);
  // A connection whose tunnel gave up (`down`) is not usable: it must be opened again.
  const connectionOpen = useConnectionUsable(tab.connId);
  const database = tab.database ?? connection?.config.default_database ?? null;

  // A tab opens its session the first time it is shown, so restoring many
  // tabs does not open a session for each one at once.
  const [shown, setShown] = useState(active);
  if (active && !shown) setShown(true);
  // A saved query's database is checked first (it may have been dropped).
  const missingDatabase = useVerifiedDatabase(tab, connectionOpen && connection !== undefined);
  const sessionAllowed = connectionOpen && shown && !tab.verifyDatabase;
  const session = useEditorSession(tab.connId, database, sessionAllowed);
  // Closing this tab with "Close others / all" asks first while a transaction is open.
  useTabGuard({ inTransaction: session.state.in_transaction });
  const refreshSession = session.refresh;
  const queryClient = useQueryClient();
  const afterRun = useCallback(() => {
    void refreshSession();
    // The run was recorded in the history.
    void queryClient.invalidateQueries({ queryKey: ["history"] });
  }, [refreshSession, queryClient]);
  const runner = useRunner(session.sessionId, afterRun);
  const completion = useCompletionSchema(tab.connId, database, sessionAllowed);
  const [formatError, setFormatError] = useState<unknown>(null);

  const viewRef = useRef<EditorView | null>(null);
  // Saved on the session's current database (it follows `USE`), else the tab's.
  const saveQuery = useSaveQueryFromTab(
    tab,
    session.state.database ?? database,
    connection?.config.default_database ?? null,
    () => viewRef.current?.state.doc.toString() ?? "",
  );
  const insertText = (text: string) => {
    const view = viewRef.current;
    if (!view) return;
    // At the cursor, or over the selection; never runs anything.
    view.dispatch({ ...view.state.replaceSelection(text), scrollIntoView: true });
    view.focus();
  };
  const kind = connection?.config.kind;
  const actions: EditorActions = {
    run: (mode: RunMode) => {
      const view = viewRef.current;
      if (view) void runner.run(view.state.doc.toString(), mode);
    },
    format: () => {
      const view = viewRef.current;
      if (!view || !kind) return;
      formatEditor(view, kind).then(
        () => setFormatError(null),
        // sql-formatter cannot parse the text: say so, with its message.
        (e: unknown) =>
          setFormatError({ code: "editor.format_failed", params: {}, detail: e instanceof Error ? e.message : String(e) }),
      );
    },
    save: () => void saveQuery.request(),
    cancel: runner.cancel,
  };
  const latestActions = useRef(actions);
  useEffect(() => {
    latestActions.current = actions;
  });

  const schema = useMemo(() => buildSchemaMap(completion.data ?? []), [completion.data]);
  const host = useCodeMirror(tab, viewRef, () => latestActions.current, kind, schema, () => {
    // An expired completion schema is read again when the editor is used.
    if (completion.isStale && completion.isEnabled && !completion.isFetching) void completion.refetch();
  });

  // The shown tab's editor takes the focus: a new tab (its cursor is at the
  // end of its text), a switch to the tab, the active tab after a restore.
  // Never from an open dialog; after a menu's close when opened from a menu.
  const activeRef = useRef(active);
  useEffect(() => {
    activeRef.current = active;
  }, [active]);
  useEffect(() => {
    const view = viewRef.current;
    if (!active || !view) return;
    focusOrWhenMenuCloses(() => {
      // Taken later (after a menu): only if this is still the shown, mounted editor.
      if (!activeRef.current || viewRef.current !== view || !view.dom.isConnected || dialogOpen()) return false;
      view.focus();
      view.dispatch({ scrollIntoView: true });
      return true;
    });
  }, [active]);

  if (connections.data && !connection) {
    return <p className="p-6 text-center text-muted-foreground">{t("editor.connection_missing")}</p>;
  }

  const ready = session.sessionId !== null && !runner.state.running;
  return (
    <div className="flex h-full flex-col">
      <EditorBar
        tab={tab}
        connection={connection}
        connectionOpen={connectionOpen}
        database={database}
        session={session}
        running={runner.state.running}
        ready={ready}
        active={active}
        onRun={(scope) => {
          const view = viewRef.current;
          if (view) actions.run(runModeFor(view.state, scope));
        }}
        onCancel={() => void runner.cancel()}
        onFormat={actions.format}
        onSave={actions.save}
        onRefreshCompletion={() => void completion.refetch()}
        completionLoading={completion.isFetching}
      />
      {formatError ? <ErrorLine error={formatError} /> : null}
      {saveQuery.error ? <ErrorLine error={saveQuery.error} /> : null}
      {missingDatabase.db ? (
        <p role="status" className="flex items-center gap-2 border-b px-2 py-1 text-xs text-amber-700 dark:text-amber-400">
          {t("editor.database_missing", { db: missingDatabase.db })}
          <button type="button" className="ml-auto underline" onClick={missingDatabase.dismiss}>
            {t("common.close")}
          </button>
        </p>
      ) : null}
      {saveQuery.dialog}
      <Group orientation="vertical" className="min-h-0 flex-1">
        <Panel id="editor" defaultSize="55" minSize="15">
          <div ref={host} className="h-full overflow-hidden" />
        </Panel>
        <Separator className="h-px bg-border transition-colors hover:bg-ring data-[separator=active]:bg-ring" />
        <Panel id="results" minSize="10">
          <ResultPanel
            state={runner.state}
            connId={tab.connId}
            kind={kind ?? "MySql"}
            readOnly={connection?.config.read_only ?? true}
            onInsert={insertText}
          />
        </Panel>
      </Group>
      {runner.state.confirm ? (
        <ConfirmDialog
          // Like the grid's dialog: without the connection's details (list not
          // loaded yet), name it by id and err on the side of Prod.
          connection={{
            name: connection?.config.name ?? tab.connId ?? "",
            environment: connection?.config.environment ?? "Prod",
          }}
          items={runner.state.confirm}
          onConfirm={runner.confirm}
          onCancel={runner.dismissConfirm}
        />
      ) : null}
    </div>
  );
}

/**
 * Creates the editor once for the tab (text and cursor restored from the
 * tab), keeps the tab's text and cursor up to date, and swaps the SQL
 * dialect and completion schema when they change.
 */
function useCodeMirror(
  tab: Tab,
  viewRef: { current: EditorView | null },
  actions: () => EditorActions,
  kind: ConnectionView_Serialize["config"]["kind"] | undefined,
  schema: ReturnType<typeof buildSchemaMap>,
  onFocus: () => void,
) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const language = useRef(new Compartment());
  const tabId = tab.id;
  const initial = useRef({ doc: tab.content ?? "", cursor: tab.cursor ?? 0, actions, onFocus, kind, schema });
  const latestFocus = useRef(onFocus);
  useEffect(() => {
    latestFocus.current = onFocus;
  });

  useEffect(() => {
    const parent = hostRef.current;
    if (!parent) return;
    const { doc, cursor } = initial.current;
    const view = new EditorView({
      parent,
      state: EditorState.create({
        doc,
        selection: EditorSelection.cursor(Math.min(cursor, doc.length)),
        extensions: [
          editorKeymap(initial.current.actions),
          ...baseExtensions(false),
          language.current.of(sqlLanguage(initial.current.kind, initial.current.schema)),
          EditorView.updateListener.of((u) => {
            if (u.docChanged || u.selectionSet) {
              useTabs.getState().update(tabId, {
                content: u.state.doc.toString(),
                cursor: u.state.selection.main.head,
              });
            }
          }),
          EditorView.domEventHandlers({
            focus: () => {
              latestFocus.current();
            },
          }),
        ],
      }),
    });
    viewRef.current = view;
    return () => {
      viewRef.current = null;
      view.destroy();
    };
  }, [tabId, viewRef]);

  useEffect(() => {
    viewRef.current?.dispatch({ effects: language.current.reconfigure(sqlLanguage(kind, schema)) });
  }, [kind, schema, viewRef]);

  return hostRef;
}

/**
 * Checks a saved query's database (`tab.verifyDatabase`) once the connection
 * is open (and known), against a freshly fetched list (a cached one may
 * predate the database: `CREATE DATABASE` since): one that no longer exists
 * is dropped from the tab, so the connection's default is used, and named
 * in `db` (`tab.missingDatabase`) for a non-blocking warning. A failed check
 * keeps the database (opening the session then reports the problem).
 */
function useVerifiedDatabase(tab: Tab, connectionReady: boolean) {
  const client = useQueryClient();
  const checking = tab.verifyDatabase === true && connectionReady;
  const connId = tab.connId;
  useEffect(() => {
    if (!checking || connId === null) return;
    let current = true;
    const wanted = tab.database ?? null;
    client.fetchQuery({ ...databasesQuery(connId), staleTime: 0 }).then(
      (databases) => {
        if (!current) return;
        if (wanted !== null && !databases.includes(wanted)) {
          useTabs.getState().update(tab.id, { database: null, verifyDatabase: undefined, missingDatabase: wanted });
        } else {
          useTabs.getState().update(tab.id, { verifyDatabase: undefined });
        }
      },
      () => {
        if (current) useTabs.getState().update(tab.id, { verifyDatabase: undefined });
      },
    );
    return () => {
      current = false;
    };
  }, [checking, client, connId, tab.id, tab.database]);
  return {
    db: tab.missingDismissed ? null : (tab.missingDatabase ?? null),
    dismiss: () => useTabs.getState().update(tab.id, { missingDismissed: true }),
  };
}

function ErrorLine({ error }: { error: unknown }) {
  const errorText = useErrorText();
  return (
    <p role="alert" className="border-b px-2 py-1 text-xs text-destructive">
      {errorText(error)}
    </p>
  );
}

/** The bar above the editor: environment, connection, database, run/stop, transaction. */
function EditorBar(props: {
  tab: Tab;
  connection: ConnectionView_Serialize | undefined;
  connectionOpen: boolean;
  database: string | null;
  session: ReturnType<typeof useEditorSession>;
  running: boolean;
  ready: boolean;
  active: boolean;
  onRun: (scope: "statement" | "all") => void;
  onCancel: () => void;
  onFormat: () => void;
  onSave: () => void;
  onRefreshCompletion: () => void;
  completionLoading: boolean;
}) {
  const { t } = useTranslation();
  const { tab, connection, session } = props;
  const openConnection = useOpenConnection();
  const databases = useDatabases(tab.connId, props.connectionOpen && props.active);
  const env = connection ? envStyles(connection.config.environment) : null;
  const tx = session.state;
  const dbOptions = useMemo(() => {
    const list = databases.data ?? [];
    return props.database && !list.includes(props.database) ? [props.database, ...list] : list;
  }, [databases.data, props.database]);

  return (
    <div className={cn("border-b-2", env?.border ?? "border-border")}>
      <div role="toolbar" aria-label={t("editor.toolbar")} className="flex flex-wrap items-center gap-1 px-2 py-1">
        {connection ? <EnvBadge environment={connection.config.environment} /> : null}
        <span className="max-w-48 truncate text-sm font-medium">{connection?.config.name}</span>
        {props.connectionOpen ? (
          <NativeSelect
            aria-label={t("editor.database")}
            className="h-7 w-44 text-xs"
            value={props.database ?? ""}
            disabled={props.running || tx.in_transaction}
            title={tx.in_transaction ? t("editor.database_locked") : undefined}
            onChange={(e) => useTabs.getState().update(tab.id, { database: e.target.value || null })}
          >
            {props.database ? null : <option value="">{t("editor.no_database")}</option>}
            {dbOptions.map((db) => (
              <option key={db} value={db}>
                {db}
              </option>
            ))}
          </NativeSelect>
        ) : (
          <Button
            size="xs"
            variant="outline"
            disabled={!connection || openConnection.isPending}
            onClick={() => connection && openConnection.mutate(connection)}
          >
            {t("editor.open_connection")}
          </Button>
        )}
        <span className="mx-1 h-5 w-px bg-border" aria-hidden />
        <Button size="xs" disabled={!props.ready} onClick={() => props.onRun("statement")} title={t("shortcuts.hint", { label: t("editor.run_hint"), keys: shortcutLabel("editor.run_statement") })}>
          <Play />
          {t("editor.run")}
        </Button>
        <Button
          size="xs"
          variant="outline"
          disabled={!props.ready}
          onClick={() => props.onRun("all")}
          title={t("shortcuts.hint", { label: t("editor.run_all_hint"), keys: shortcutLabel("editor.run_all") })}
        >
          <PlayCircle />
          {t("editor.run_all")}
        </Button>
        <Button size="xs" variant="outline" disabled={!props.running} onClick={props.onCancel} title={t("editor.stop_hint")}>
          <Square />
          {t("editor.stop")}
        </Button>
        <span className="mx-1 h-5 w-px bg-border" aria-hidden />
        <label className="flex items-center gap-1 text-xs">
          <input
            type="checkbox"
            checked={tx.manual_tx}
            disabled={!session.sessionId || props.running || tx.in_transaction}
            onChange={(e) => void session.setManual(e.target.checked)}
          />
          {t("editor.manual_tx")}
        </label>
        <Button
          size="xs"
          variant="outline"
          disabled={!session.sessionId || props.running || !tx.in_transaction}
          onClick={() => void session.commit()}
        >
          <Check />
          {t("editor.commit")}
        </Button>
        <Button
          size="xs"
          variant="outline"
          disabled={!session.sessionId || props.running || !tx.in_transaction}
          onClick={() => void session.rollback()}
        >
          <Undo2 />
          {t("editor.rollback")}
        </Button>
        <span className={cn("text-xs", tx.in_transaction ? "text-amber-600 dark:text-amber-400" : "text-muted-foreground")}>
          {tx.in_transaction ? t("editor.tx.in_transaction") : t("editor.tx.autocommit")}
        </span>
        <span className="ml-auto flex items-center gap-1">
          <Button size="icon-xs" variant="ghost" onClick={props.onSave} aria-label={t("editor.save")} title={t("shortcuts.hint", { label: t("editor.save_hint"), keys: shortcutLabel("editor.save") })}>
            <Save />
          </Button>
          <Button size="icon-xs" variant="ghost" onClick={props.onFormat} aria-label={t("editor.format")} title={t("shortcuts.hint", { label: t("editor.format_hint"), keys: shortcutLabel("editor.format") })}>
            <WandSparkles />
          </Button>
          <Button
            size="icon-xs"
            variant="ghost"
            disabled={!props.connectionOpen || !props.database || props.completionLoading}
            onClick={props.onRefreshCompletion}
            aria-label={t("editor.refresh_completion")}
            title={t("editor.refresh_completion")}
          >
            {props.completionLoading ? <RefreshCw className="animate-spin" /> : <ListChecks />}
          </Button>
        </span>
      </div>
      {session.error ? <ErrorLine error={session.error} /> : null}
    </div>
  );
}
