import { AlertTriangle, Loader2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import type { ConfirmItem_Serialize } from "@/ipc/bindings";
import { useErrorText } from "@/ipc/client";
import { cn } from "@/lib/utils";
import { ResultTablePlaceholder } from "./ResultTablePlaceholder";
import type { Message, RunState } from "./runModel";

const MESSAGES = "messages";

/** The tab shown after a run: the messages when something failed, else the first result set. */
function defaultTab(state: RunState): string {
  const failed = state.messages.some((m) => m.kind === "error" || m.kind === "blocked");
  return failed || state.results.length === 0 ? MESSAGES : `result-${state.results[0]!.n}`;
}

/**
 * Below the editor: one "Result N" tab per result set of the run, and
 * "Messages" (row counts, timings, warnings, errors). When a run finishes,
 * the panel switches to the first result set, or to Messages if a statement
 * failed or nothing returned rows; afterwards the user's choice stays.
 */
export function ResultPanel({
  state,
  onDismissConfirm,
}: {
  state: RunState;
  onDismissConfirm: () => void;
}) {
  const { t } = useTranslation();
  const [selected, setSelected] = useState(() => defaultTab(state));
  const [wasRunning, setWasRunning] = useState(state.running);
  // Adjusted while rendering (not in an effect), when a run ends.
  if (wasRunning !== state.running) {
    setWasRunning(state.running);
    if (!state.running) setSelected(defaultTab(state));
  }
  const exists = selected === MESSAGES || state.results.some((r) => `result-${r.n}` === selected);
  const value = exists ? selected : MESSAGES;

  if (state.confirm) return <PendingConfirmation items={state.confirm} onCancel={onDismissConfirm} />;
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
          <div className="min-h-0 flex-1">
            <ResultTablePlaceholder view={r.view} label={t("results.result_n", { n: r.n })} />
          </div>
          <p className="border-t px-2 py-1 text-xs text-muted-foreground">
            {t("results.footer", { statement: r.statement, count: r.view.total_buffered, ms: r.view.elapsed_ms })}
            {r.view.has_more ? ` · ${t("results.first_rows", { count: r.view.first_page.length })}` : null}
            {r.view.truncated ? ` · ${t("results.truncated")}` : null}
          </p>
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
    </Tabs>
  );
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

/**
 * Statements that need confirming before they run. Nothing ran. Confirming
 * (typing the object's name on Prod) belongs to the confirm dialog, so this
 * only lists them and lets the user go back to the editor.
 */
function PendingConfirmation({ items, onCancel }: { items: ConfirmItem_Serialize[]; onCancel: () => void }) {
  const { t } = useTranslation();
  return (
    <div role="alert" className="grid content-start gap-2 p-3 text-sm">
      <p className="flex items-center gap-2 font-medium">
        <AlertTriangle className="size-4 text-amber-600" aria-hidden />
        {t("results.confirm_needed")}
      </p>
      <ul className="grid gap-1">
        {items.map((item) => (
          <li key={item.statement_index} className="rounded border px-2 py-1">
            <span className="text-xs text-muted-foreground">
              {t("results.confirm_item", {
                n: item.statement_index + 1,
                reason:
                  item.reason.kind === "prod_write"
                    ? t("results.confirm_reason.prod_write")
                    : t("results.confirm_reason.dangerous"),
              })}
            </span>
            <pre className="font-mono text-xs whitespace-pre-wrap">{item.sql_preview}</pre>
          </li>
        ))}
      </ul>
      <p className="text-xs text-muted-foreground">{t("results.confirm_unavailable")}</p>
      <Button type="button" variant="outline" size="sm" className="justify-self-start" onClick={onCancel}>
        {t("common.cancel")}
      </Button>
    </div>
  );
}
