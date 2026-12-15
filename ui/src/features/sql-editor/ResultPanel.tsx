import { Loader2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import type { DataSourceKind } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { useTabGuard } from "@/app/tabGuards";
import { HistoryPanel } from "@/features/history/HistoryPanel";
import { pendingCount } from "@/features/table-data/editState";
import { NO_EDITS, type ResultEditState, type ResultSortState, ResultView } from "./ResultView";
import type { Message, RunState } from "./runModel";

const MESSAGES = "messages";
const HISTORY = "history";

/** The tab shown after a run: the messages when something failed, else the first result set. */
function defaultTab(state: RunState): string {
  const failed = state.messages.some((m) => m.kind === "error" || m.kind === "blocked");
  return failed || state.results.length === 0 ? MESSAGES : `result-${state.results[0]!.n}`;
}

/**
 * Below the editor: one "Result N" tab per result set of the run,
 * "Messages" (row counts, timings, warnings, errors) and "History". When a run finishes,
 * the panel switches to the first result set, or to Messages if a statement
 * failed or nothing returned rows; afterwards the user's choice stays.
 */
export function ResultPanel({
  state,
  connId,
  kind,
  readOnly,
  onInsert,
}: {
  state: RunState;
  /** The connection the results come from (edits of `editable_table` results go there). */
  connId: string | null;
  kind: DataSourceKind;
  readOnly: boolean;
  /** Inserts SQL from the history at the editor's cursor (or over its selection). */
  onInsert: (sql: string) => void;
}) {
  const { t } = useTranslation();
  const [selected, setSelected] = useState(() => defaultTab(state));
  const [wasRunning, setWasRunning] = useState(state.running);
  // Adjusted while rendering (not in an effect), when a run ends.
  if (wasRunning !== state.running) {
    setWasRunning(state.running);
    if (!state.running) setSelected(defaultTab(state));
  }
  // What each result's view keeps, by result id: a result tab not shown is
  // unmounted, and comes back as it was (the backend's sort, pending edits,
  // read-only after an apply). Results of an earlier run are dropped.
  const [kept, setKept] = useState<ReadonlyMap<string, KeptResult>>(() => new Map());
  const [keptOf, setKeptOf] = useState(state.results);
  if (keptOf !== state.results) {
    setKeptOf(state.results);
    const ids = new Set(state.results.map((r) => r.view.result_id));
    if ([...kept.keys()].some((id) => !ids.has(id))) setKept(new Map([...kept].filter(([id]) => ids.has(id))));
  }
  const keep = (id: string, change: (k: KeptResult) => KeptResult) =>
    setKept((m) => {
      const known = m.get(id) ?? {};
      const next = change(known);
      return next === known ? m : new Map(m).set(id, next);
    });
  // Only the newest generation of a result's order is kept.
  const onSorted = (id: string) => (sorted: ResultSortState) =>
    keep(id, (k) => (k.sorted && k.sorted.generation >= sorted.generation ? k : { ...k, sorted }));
  // Changes from the view, also from an apply that ends after it was unmounted.
  const onEdits = (id: string) => (change: Partial<ResultEditState>) =>
    keep(id, (k) => {
      const edits = k.edits ?? NO_EDITS;
      const same = (Object.keys(change) as (keyof ResultEditState)[]).every((f) => edits[f] === change[f]);
      return same && k.edits ? k : { ...k, edits: { ...edits, ...change } };
    });
  // Pending edits of any result (shown or not) make "Close others / all" ask first.
  useTabGuard({ pendingEdits: [...kept.values()].some((k) => k.edits !== undefined && pendingCount(k.edits.pending) > 0) });
  const exists = selected === MESSAGES || selected === HISTORY || state.results.some((r) => `result-${r.n}` === selected);
  const value = exists ? selected : MESSAGES;

  return (
    <Tabs value={value} onValueChange={setSelected} className="h-full gap-0">
      <div className="flex items-center gap-2 border-b px-2 py-1">
        <TabsList className="h-8">
          {state.results.map((r) => (
            <TabsTrigger key={r.n} value={`result-${r.n}`} className="px-3 text-xs">
              {t("results.result_n", { n: r.n })}
            </TabsTrigger>
          ))}
          <TabsTrigger value={MESSAGES} className="px-3 text-xs">
            {t("results.messages")}
          </TabsTrigger>
          <TabsTrigger value={HISTORY} className="px-3 text-xs">
            {t("history.title")}
          </TabsTrigger>
        </TabsList>
        {state.running ? (
          <span className="flex items-center gap-1 text-xs text-muted-foreground">
            <Loader2 className="size-3 animate-spin" aria-hidden />
            {t("results.running")}
          </span>
        ) : null}
      </div>
      {state.results.map((r) => (
        <TabsContent key={r.n} value={`result-${r.n}`} className="flex min-h-0 flex-col">
          {/* Keyed by the result: a new run starts with fresh edit state. */}
          <ResultView
            key={r.view.result_id}
            result={r}
            connId={connId}
            kind={kind}
            readOnly={readOnly}
            sorted={kept.get(r.view.result_id)?.sorted}
            onSorted={onSorted(r.view.result_id)}
            edits={kept.get(r.view.result_id)?.edits}
            onEdits={onEdits(r.view.result_id)}
          />
        </TabsContent>
      ))}
      <TabsContent value={MESSAGES} className="min-h-0 overflow-auto p-2">
        {state.messages.length === 0 ? (
          <p className="text-sm text-muted-foreground">{state.running ? t("results.running") : t("results.no_messages")}</p>
        ) : (
          <ul className="grid gap-1 font-mono text-xs">
            {state.messages.map((m, i) => (
              <MessageLine key={i} message={m} />
            ))}
          </ul>
        )}
      </TabsContent>
      <TabsContent value={HISTORY} className="min-h-0">
        <HistoryPanel onInsert={onInsert} />
      </TabsContent>
    </Tabs>
  );
}

/** What a result's view keeps while unmounted. */
interface KeptResult {
  sorted?: ResultSortState;
  edits?: ResultEditState;
}

function MessageLine({ message: m }: { message: Message }) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  let text: string;
  let tone = "";
  switch (m.kind) {
    case "rows":
      text = t("results.rows", { n: m.statement, count: m.rows, ms: m.ms });
      if (m.truncated) text += ` · ${t("results.truncated")}`;
      break;
    case "affected":
      text =
        m.lastInsertId === null
          ? t("results.affected", { n: m.statement, count: m.rows, ms: m.ms })
          : t("results.affected_insert_id", { n: m.statement, count: m.rows, ms: m.ms, id: m.lastInsertId });
      break;
    case "error":
      text =
        m.statement === null
          ? errorText(m.error)
          : t("results.statement_error", { n: m.statement, message: errorText(m.error), ms: m.ms ?? 0 });
      tone = "text-destructive";
      break;
    case "warning":
      text = errorText(m.error);
      tone = "text-amber-600 dark:text-amber-400";
      break;
    case "blocked":
      text = t("results.blocked", { n: m.statement, message: errorText({ code: m.code, params: {}, detail: null }) });
      tone = "text-destructive";
      break;
    case "confirm_cancelled":
      text = t("results.confirm_cancelled");
      tone = "text-muted-foreground";
      break;
    case "confirm_expired":
      text = t("results.confirm_expired");
      tone = "text-muted-foreground";
      break;
    case "done":
      text = t("results.done", {
        count: m.statements,
        ms: m.ms,
        tx: m.inTransaction ? t("editor.tx.in_transaction") : t("editor.tx.autocommit"),
      });
      tone = "text-muted-foreground";
      break;
  }
  return <li className={cn("break-words whitespace-pre-wrap", tone)}>{text}</li>;
}
