import { type CompletionContext, type CompletionResult, snippetCompletion } from "@codemirror/autocomplete";
import { json, jsonLanguage } from "@codemirror/lang-json";
import { EditorState, Prec } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { Play, Square } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { mongoTarget, type Tab, useTabs } from "@/app/tabsStore";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { NativeSelect } from "@/components/ui/native-select";
import { ConnectionClosedBar, useConnectionUsable } from "@/features/connections/ConnectionClosed";
import { useConnections } from "@/features/connections/queries";
import { useGatedCall } from "@/features/safety/useGatedCall";
import { baseExtensions } from "@/features/sql-editor/editorSetup";
import {
  type AggregateRequest,
  commands,
  type ConnectionView_Serialize,
  type DocResultView_Serialize,
  type DocTarget,
  type ExplainTarget_Deserialize,
  type ExplainVerbosity,
  type FindRequest_Deserialize,
} from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { DocResultView, type DocWrites, PLACEHOLDER_CONNECTION } from "./DocResultView";
import { ExplainView } from "./ExplainView";
import { defaultTabState, type MongoTabState } from "./mongoTabState";
import { useMongoCollections, useMongoDatabases } from "./queries";
import { type FindFields, QueryBar } from "./QueryBar";

/** Documents per page of a buffered result (the backend's first page holds as many). */
const PAGE_SIZE = 500;

/** What a run asks: a find or an aggregation, as sent. */
type RunRequest = { kind: "find"; req: FindRequest_Deserialize } | { kind: "aggregate"; req: AggregateRequest };

/** The shown result: its page at buffer `offset`, and the request it answers (run again after a write). */
interface Shown {
  view: DocResultView_Serialize;
  offset: number;
  request: RunRequest;
}

const releaseResult = (resultId: string) => void call(commands.releaseResult(resultId)).catch(() => undefined);

/**
 * The editor's runs and the result they show. A find is
 * `mongo_find(…, origin: "editor")` (buffered, recorded in the history);
 * an aggregation is `mongo_aggregate` behind the safety gate (the backend
 * classifies the pipeline: a `$out` / `$merge` one is a write, confirmed
 * on Prod and blocked on a read-only connection).
 *
 * Every request sent has a new op id (a confirmed aggregation is sent again
 * under another one); Cancel stops the request running by its op id. One
 * run at a time: another waits until it is over. Pages of the buffered
 * result are read with `mongo_fetch_docs`. A result belongs to the
 * connection: the shown one is released before another is shown and when
 * the tab closes (one arriving after that is released at once).
 */
function useEditorRuns(connId: string | null, connection: ConnectionView_Serialize | undefined, usable: boolean) {
  const [shown, setShown] = useState<Shown | null>(null);
  const [running, setRunning] = useState(false);
  const [paging, setPaging] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const shownId = useRef<string | null>(null);
  /** The op id of the request running on the server, if one is. */
  const opRef = useRef<string | null>(null);
  /** A run or a page read is under way (set at once: a second one in the same moment is refused). */
  const busyRef = useRef(false);
  const closed = useRef(false);

  useEffect(() => {
    closed.current = false;
    return () => {
      closed.current = true;
      // Checked once the commit is over: StrictMode (development) unmounts and
      // mounts again at once, and the result must survive that.
      queueMicrotask(() => {
        if (!closed.current) return;
        if (opRef.current) void call(commands.mongoCancel(opRef.current)).catch(() => undefined);
        if (shownId.current) releaseResult(shownId.current);
        shownId.current = null;
      });
    };
  }, []);

  /** Sends `request` once under a new op id (kept in `opRef` while it runs). */
  const send = useCallback(
    async <T,>(start: (opId: string) => Promise<T>): Promise<T> => {
      const opId = crypto.randomUUID();
      opRef.current = opId;
      try {
        return await start(opId);
      } finally {
        if (opRef.current === opId) opRef.current = null;
      }
    },
    [],
  );

  const aggregate = useGatedCall(
    (token, req: AggregateRequest) => send((opId) => call(commands.mongoAggregate(connId ?? "", req, opId, token))),
    connection ?? PLACEHOLDER_CONNECTION,
  );

  const show = (view: DocResultView_Serialize, request: RunRequest) => {
    if (closed.current) {
      releaseResult(view.result_id);
      return false;
    }
    if (shownId.current && shownId.current !== view.result_id) releaseResult(shownId.current);
    shownId.current = view.result_id;
    setShown({ view, offset: 0, request });
    return true;
  };

  /** Runs `request`; then, when `offset` is given, shows the page there (a reload after a write). */
  const run = async (request: RunRequest, offset = 0) => {
    // Nothing is sent while the connection cannot be used (whatever asked: a button, a key, paging).
    if (!connId || !usable || busyRef.current) return;
    if (request.kind === "aggregate" && !connection) return;
    busyRef.current = true;
    setRunning(true);
    setError(null);
    try {
      const view =
        request.kind === "find"
          ? await send((opId) => call(commands.mongoFind(connId, request.req, opId, "editor")))
          : await aggregate(request.req);
      // A confirmation cancelled, or blocked (the gate showed why): nothing ran.
      if (view === null) return;
      if (!show(view, request)) return;
      if (offset > 0 && offset < view.total_buffered) {
        const page = await call(commands.mongoFetchDocs(view.result_id, offset, PAGE_SIZE));
        if (!closed.current && shownId.current === view.result_id) setShown({ view: { ...view, page }, offset, request });
      }
    } catch (e) {
      if (!closed.current) setError(e);
    } finally {
      busyRef.current = false;
      if (!closed.current) setRunning(false);
    }
  };

  const goTo = async (offset: number) => {
    if (!shown || busyRef.current) return;
    busyRef.current = true;
    setPaging(true);
    setError(null);
    try {
      const page = await call(commands.mongoFetchDocs(shown.view.result_id, offset, PAGE_SIZE));
      if (!closed.current && shownId.current === shown.view.result_id) setShown({ ...shown, view: { ...shown.view, page }, offset });
    } catch (e) {
      if (!closed.current) setError(e);
    } finally {
      busyRef.current = false;
      if (!closed.current) setPaging(false);
    }
  };

  return {
    shown,
    running,
    paging,
    error,
    run: (request: RunRequest) => void run(request),
    reload: () => {
      if (shown) void run(shown.request, shown.offset);
    },
    goTo: (offset: number) => void goTo(offset),
    cancel: () => {
      if (opRef.current) void call(commands.mongoCancel(opRef.current)).catch(() => undefined);
    },
  };
}

const findRequest = (target: DocTarget, f: FindFields): FindRequest_Deserialize => ({
  target,
  filter: f.filter,
  projection: f.projection,
  sort: f.sort,
  skip: f.skip,
  limit: f.limit,
});
const fieldsOf = (s: MongoTabState): FindFields => ({ filter: s.filter, projection: s.projection, sort: s.sort, skip: s.skip, limit: s.limit });

/**
 * A MongoDB query editor on one collection (chosen with the database and
 * collection pickers): find (the query bar's fields) or aggregate (a
 * pipeline editor). The mode, collection and texts live in the tab's
 * `mongoState` (autosaved). Run (⌘/Ctrl+Enter) shows the buffered result
 * in the result view (a pipeline's output, or a find with a projection,
 * cannot be edited: the backend says why); Cancel stops it. Explain (query
 * plan or execution statistics) cannot be cancelled: it has no op id.
 */
export function MongoQueryTab({ tab }: { tab: Tab }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  // The store's tab: the editors write to it as the user types.
  const live = useTabs((s) => s.tabs.find((x) => x.id === tab.id)) ?? tab;
  const target = mongoTarget(live) ?? { database: live.database ?? "", collection: "" };
  const state = live.mongoState ?? defaultTabState(target);
  const connId = live.connId;
  const connection = useConnections().data?.find((c) => c.config.id === connId);
  const usable = useConnectionUsable(connId);
  const runs = useEditorRuns(connId, connection, usable);
  const patch = (p: Partial<MongoTabState>) => useTabs.getState().updateMongoState(live.id, p);

  // A database picked whose collection is not chosen yet: the target (stored with the tab) changes only with a collection.
  const [pendingDb, setPendingDb] = useState<string | null>(null);
  const [verbosity, setVerbosity] = useState<ExplainVerbosity>("query_planner");
  const [explain, setExplain] = useState<{ kind: "running" } | { kind: "done"; text: string } | { kind: "error"; error: unknown } | null>(null);
  const [pipelineProblem, setPipelineProblem] = useState<unknown>(null);
  const checkingRef = useRef(false);
  const [checking, setChecking] = useState(false);

  const choosing = pendingDb !== null;
  // An aggregation goes through the gate, which names the connection: it waits for it.
  const canRun = connId !== null && usable && !choosing && !runs.running && !checking && target.collection !== "" && (state.mode === "find" || connection !== undefined);

  const runPipeline = async (pipeline: string) => {
    if (!canRun || !connId || checkingRef.current) return;
    checkingRef.current = true;
    setChecking(true);
    setPipelineProblem(null);
    try {
      await call(commands.mongoCheckJson(connId, pipeline, "pipeline"));
    } catch (e) {
      setPipelineProblem(e);
      return;
    } finally {
      checkingRef.current = false;
      setChecking(false);
    }
    runs.run({ kind: "aggregate", req: { target, pipeline } });
  };

  const runExplain = async () => {
    if (!connId || !usable || explain?.kind === "running") return;
    const explainTarget: ExplainTarget_Deserialize =
      state.mode === "find" ? { t: "find", v: findRequest(target, fieldsOf(state)) } : { t: "aggregate", v: { target, pipeline: state.pipeline } };
    setExplain({ kind: "running" });
    try {
      setExplain({ kind: "done", text: await call(commands.mongoExplain(connId, explainTarget, verbosity)) });
    } catch (error) {
      setExplain({ kind: "error", error });
    }
  };

  const shown = runs.shown;
  // Writes go to the collection the shown documents came from, even after the pickers moved on.
  const resultTarget = shown?.request.req.target ?? target;
  const writes: DocWrites | null = connection && connId ? { connection, connId, target: resultTarget, reload: runs.reload } : null;
  const busy = runs.running || runs.paging;

  return (
    <div className="flex h-full min-h-0 flex-col">
      <ConnectionClosedBar connId={connId} />
      {/* Every control that needs the connection is disabled while it cannot be used (the editors keep their text). */}
      <fieldset disabled={!usable} className="contents">
        <div className="flex flex-wrap items-center gap-2 border-b px-2 py-1 text-xs">
          <TargetPickers
            connId={connId}
            target={target}
            pendingDb={pendingDb}
            onDatabase={(db) => setPendingDb(db === target.database ? null : db)}
            onCollection={(collection) => {
              const database = pendingDb ?? target.database;
              setPendingDb(null);
              patch({ target: { database, collection } });
            }}
          />
          <div role="group" aria-label={t("mongo.editor.mode")} className="flex">
            <ModeButton active={state.mode === "find"} onClick={() => patch({ mode: "find" })}>
              {t("mongo.editor.find")}
            </ModeButton>
            <ModeButton active={state.mode === "aggregate"} onClick={() => patch({ mode: "aggregate" })}>
              {t("mongo.editor.aggregate")}
            </ModeButton>
          </div>
          <span className="ml-auto flex items-center gap-1">
            <NativeSelect
              aria-label={t("mongo.explain.verbosity")}
              value={verbosity}
              onChange={(e) => setVerbosity(e.target.value as ExplainVerbosity)}
              className="h-7 w-auto text-xs md:text-xs"
            >
              <option value="query_planner">{t("mongo.explain.query_planner")}</option>
              <option value="execution_stats">{t("mongo.explain.execution_stats")}</option>
            </NativeSelect>
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-7"
              disabled={connId === null || choosing || explain?.kind === "running" || target.collection === ""}
              onClick={() => void runExplain()}
            >
              {t("mongo.explain.button")}
            </Button>
          </span>
        </div>
        {explain?.kind === "running" ? (
          <p role="status" className="border-b px-2 py-1 text-xs text-muted-foreground">
            {t("mongo.explain.not_cancellable")}
          </p>
        ) : null}
        {explain?.kind === "error" ? (
          <p role="alert" className="border-b px-2 py-1 text-xs text-destructive">
            {errorText(explain.error)}
          </p>
        ) : null}
        {choosing ? (
          <p className="border-b px-2 py-2 text-xs text-muted-foreground">{t("mongo.editor.choose_hint", { db: pendingDb })}</p>
        ) : state.mode === "find" ? (
          <QueryBar
            connId={connId}
            target={target}
            value={fieldsOf(state)}
            onChange={patch}
            running={runs.running}
            onRun={(fields) => runs.run({ kind: "find", req: findRequest(target, fields) })}
            onCancel={runs.cancel}
          />
        ) : (
          <div className="grid gap-1 border-b p-2">
            <PipelineEditor
              label={t("mongo.editor.pipeline")}
              value={state.pipeline}
              invalid={pipelineProblem !== null}
              onChange={(pipeline) => patch({ pipeline })}
              onRun={(pipeline) => void runPipeline(pipeline)}
            />
            <div className="flex items-center gap-2">
              <Button type="button" size="sm" className="h-7" disabled={!canRun} onClick={() => void runPipeline(state.pipeline)} title={t("mongo.query.run_hint")}>
                <Play className="size-3.5" aria-hidden />
                {t("mongo.query.run")}
              </Button>
              {runs.running ? (
                <Button type="button" size="sm" variant="outline" className="h-7" onClick={runs.cancel}>
                  <Square className="size-3.5" aria-hidden />
                  {t("mongo.query.cancel")}
                </Button>
              ) : null}
              {pipelineProblem ? (
                <p role="alert" className="text-xs text-destructive">
                  {`${t("mongo.editor.pipeline_short")}: ${errorText(pipelineProblem)}`}
                </p>
              ) : null}
            </div>
          </div>
        )}
        {runs.error ? (
          <p role="alert" className="border-b px-2 py-1 text-xs text-destructive">
            {errorText(runs.error)}
          </p>
        ) : null}
        <div className="min-h-0 flex-1">
          {shown ? (
            <DocResultView
              view={shown.view}
              rowOffset={shown.offset}
              busy={busy}
              pager={{
                from: shown.offset + 1,
                to: shown.offset + shown.view.page.rows.length,
                canPrev: shown.offset > 0,
                canNext: shown.view.page.has_more,
                onPrev: () => runs.goTo(Math.max(0, shown.offset - PAGE_SIZE)),
                onNext: () => runs.goTo(shown.offset + PAGE_SIZE),
              }}
              writes={writes}
              exportName={resultTarget.collection}
            />
          ) : runs.running ? (
            <p className="p-3 text-sm text-muted-foreground">{t("mongo.editor.running")}</p>
          ) : null}
        </div>
        {explain?.kind === "done" ? (
          <Dialog open onOpenChange={(open) => (open ? undefined : setExplain(null))}>
            <DialogContent className="sm:max-w-3xl" aria-describedby={undefined}>
              <DialogHeader>
                <DialogTitle>{t("mongo.explain.title")}</DialogTitle>
              </DialogHeader>
              <ExplainView text={explain.text} />
            </DialogContent>
          </Dialog>
        ) : null}
      </fieldset>
    </div>
  );
}

/**
 * The database and collection the tab queries. Picking a database lists its
 * collections; the tab's target changes when a collection is picked.
 */
function TargetPickers({
  connId,
  target,
  pendingDb,
  onDatabase,
  onCollection,
}: {
  connId: string | null;
  target: DocTarget;
  pendingDb: string | null;
  onDatabase: (db: string) => void;
  onCollection: (collection: string) => void;
}) {
  const { t } = useTranslation();
  const db = pendingDb ?? target.database;
  const databases = useMongoDatabases(connId ?? "", connId !== null);
  const collections = useMongoCollections(connId ?? "", db, connId !== null && db !== "");
  // The current ones are listed even before (or without) the server's lists.
  const dbNames = withCurrent(databases.data ?? [], target.database);
  const collNames = pendingDb !== null ? (collections.data?.map((c) => c.name) ?? []) : withCurrent(collections.data?.map((c) => c.name) ?? [], target.collection);
  return (
    <>
      <NativeSelect aria-label={t("mongo.editor.database")} value={db} onChange={(e) => onDatabase(e.target.value)} className="h-7 w-auto max-w-48 text-xs md:text-xs">
        {dbNames.map((name) => (
          <option key={name} value={name}>
            {name}
          </option>
        ))}
      </NativeSelect>
      <NativeSelect
        aria-label={t("mongo.editor.collection")}
        value={pendingDb !== null ? "" : target.collection}
        onChange={(e) => {
          if (e.target.value !== "") onCollection(e.target.value);
        }}
        className="h-7 w-auto max-w-56 text-xs md:text-xs"
      >
        {pendingDb !== null ? <option value="">{t("mongo.editor.choose_collection")}</option> : null}
        {collNames.map((name) => (
          <option key={name} value={name}>
            {name}
          </option>
        ))}
      </NativeSelect>
    </>
  );
}

function withCurrent(names: string[], current: string): string[] {
  return current === "" || names.includes(current) ? names : [current, ...names];
}

function ModeButton({ active, onClick, children }: { active: boolean; onClick: () => void; children: string }) {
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

/** Common stages, as `$name: …` (inside the stage's braces) with fields to fill in. */
const STAGE_SNIPPETS: [label: string, body: string][] = [
  ["$match", "$match: {${}}"],
  ["$project", "$project: {${}}"],
  ["$group", '$group: {_id: ${"$field"}, ${count}: {$sum: 1}}'],
  ["$sort", "$sort: {${field}: ${1}}"],
  ["$limit", "$limit: ${10}"],
  ["$skip", "$skip: ${0}"],
  ["$unwind", '$unwind: ${"$field"}'],
  ["$lookup", '$lookup: {from: ${"collection"}, localField: ${"field"}, foreignField: ${"field"}, as: ${"joined"}}'],
  ["$addFields", "$addFields: {${}}"],
  ["$count", '$count: ${"count"}'],
  ["$out", '$out: ${"collection"}'],
  ["$merge", '$merge: {into: ${"collection"}}'],
];

/** Stage snippets after a `$`: the stage alone inside `{`, else the whole `{…}` stage. */
function stageCompletions(ctx: CompletionContext): CompletionResult | null {
  const word = ctx.matchBefore(/\$\w*/);
  if (!word && !ctx.explicit) return null;
  const from = word?.from ?? ctx.pos;
  const inBraces = /\{\s*$/.test(ctx.state.sliceDoc(Math.max(0, from - 200), from));
  return {
    from,
    options: STAGE_SNIPPETS.map(([label, body]) => snippetCompletion(inBraces ? body : `{${body}}`, { label, type: "keyword" })),
    validFor: /^\$\w*$/,
  };
}

/** A multi-line shell-JSON pipeline editor with stage snippets; ⌘/Ctrl+Enter runs it. */
function PipelineEditor({
  label,
  value,
  invalid,
  onChange,
  onRun,
}: {
  label: string;
  value: string;
  invalid: boolean;
  onChange: (text: string) => void;
  onRun: (text: string) => void;
}) {
  const host = useRef<HTMLDivElement>(null);
  const viewRef = useRef<EditorView | null>(null);
  const latest = useRef({ value, onChange, onRun, label });
  useLayoutEffect(() => {
    latest.current = { value, onChange, onRun, label };
  });

  useEffect(() => {
    if (!host.current) return;
    const initial = latest.current;
    const view = new EditorView({
      parent: host.current,
      state: EditorState.create({
        doc: initial.value,
        extensions: [
          Prec.highest(
            keymap.of([
              {
                key: "Mod-Enter",
                run: (v) => {
                  latest.current.onRun(v.state.doc.toString());
                  return true;
                },
              },
            ]),
          ),
          ...baseExtensions(false),
          json(),
          jsonLanguage.data.of({ autocomplete: stageCompletions }),
          EditorView.contentAttributes.of({ "aria-label": initial.label }),
          EditorView.updateListener.of((u) => {
            if (u.docChanged) latest.current.onChange(u.state.doc.toString());
          }),
        ],
      }),
    });
    viewRef.current = view;
    return () => {
      viewRef.current = null;
      view.destroy();
    };
  }, []);

  // A value set from outside (a restored tab) replaces the text.
  useEffect(() => {
    const view = viewRef.current;
    if (view && view.state.doc.toString() !== value) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: value } });
    }
  }, [value]);

  return <div ref={host} aria-invalid={invalid} className={cn("h-40 min-w-0 overflow-hidden rounded-md border", invalid && "border-destructive")} />;
}
