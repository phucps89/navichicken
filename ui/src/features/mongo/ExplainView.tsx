import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/utils";

/** One stage of the winning plan; the counts only with `executionStats`. */
export interface PlanStage {
  stage: string;
  indexName: string | null;
  nReturned: string | null;
  /** `executionTimeMillisEstimate` of the stage. */
  timeMs: string | null;
  children: PlanStage[];
}

/** A pipeline stage after the query part of an aggregation (`$group`, `$sort`, …). */
export interface PipelineStage {
  stage: string;
  nReturned: string | null;
  timeMs: string | null;
}

/** What `executionStats` says about the whole query. */
export interface ExplainTotals {
  nReturned: string | null;
  executionTimeMillis: string | null;
  totalDocsExamined: string | null;
  totalKeysExamined: string | null;
}

export interface ExplainSummary {
  /** The winning plan's root stage; `null` when none was found. */
  root: PlanStage | null;
  totals: ExplainTotals | null;
  pipeline: PipelineStage[];
}

type Json = Record<string, unknown>;

const isObject = (v: unknown): v is Json => typeof v === "object" && v !== null && !Array.isArray(v);

/** A count as text: a plain number, or a relaxed Extended JSON number wrapper (`{$numberLong: "…"}`). */
function countText(v: unknown): string | null {
  if (typeof v === "number") return String(v);
  if (isObject(v)) {
    const wrapped = v.$numberLong ?? v.$numberInt ?? v.$numberDouble;
    if (typeof wrapped === "string") return wrapped;
  }
  return null;
}

/** The stages a plan stage reads from, in the server's order. */
function inputsOf(node: Json): Json[] {
  const out: Json[] = [];
  for (const key of ["inputStage", "outerStage", "innerStage", "thenStage", "elseStage"]) {
    if (isObject(node[key])) out.push(node[key]);
  }
  if (Array.isArray(node.inputStages)) out.push(...node.inputStages.filter(isObject));
  // A sharded plan: each shard's own plan (or execution stages).
  if (Array.isArray(node.shards)) {
    for (const shard of node.shards.filter(isObject)) {
      const plan = winningOf(shard.winningPlan) ?? (isObject(shard.executionStages) ? shard.executionStages : null);
      if (plan) out.push(plan);
    }
  }
  return out;
}

/** The plan tree of a `winningPlan` (the slot-based engine nests it under `queryPlan`). */
function winningOf(plan: unknown): Json | null {
  if (!isObject(plan)) return null;
  if (isObject(plan.queryPlan)) return plan.queryPlan;
  return typeof plan.stage === "string" ? plan : null;
}

/**
 * The plan stage tree, with each stage's counts taken from the execution
 * stages when those have the same shape (the classic engine). The
 * slot-based engine's execution tree is made of other stages: then only the
 * totals are shown.
 */
function toStage(plan: Json, exec: Json | null): PlanStage {
  const matching = exec !== null && exec.stage === plan.stage ? exec : null;
  const planInputs = inputsOf(plan);
  const execInputs = matching ? inputsOf(matching) : [];
  return {
    stage: String(plan.stage),
    indexName: typeof plan.indexName === "string" ? plan.indexName : null,
    nReturned: matching ? countText(matching.nReturned) : null,
    timeMs: matching ? countText(matching.executionTimeMillisEstimate) : null,
    children: planInputs.map((input, i) => toStage(input, execInputs[i] ?? null)),
  };
}

/**
 * Reads `mongo_explain`'s output (relaxed Extended JSON): the winning plan
 * of a find, or of an aggregation (at the top, or in its first stage's
 * `$cursor`, then the remaining pipeline stages), and the
 * `executionStats` totals. `null` when the text is not a JSON object.
 */
export function readExplain(text: string): ExplainSummary | null {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    return null;
  }
  if (!isObject(raw)) return null;
  let part: Json = raw;
  let pipeline: PipelineStage[] = [];
  if (!isObject(raw.queryPlanner) && Array.isArray(raw.stages)) {
    const [first, ...rest] = raw.stages.filter(isObject);
    if (first && isObject(first.$cursor)) part = first.$cursor;
    pipeline = rest.map((s) => ({
      stage: Object.keys(s).find((k) => k.startsWith("$")) ?? "?",
      nReturned: countText(s.nReturned),
      timeMs: countText(s.executionTimeMillisEstimate),
    }));
  }
  const planner = isObject(part.queryPlanner) ? part.queryPlanner : null;
  const plan = winningOf(planner?.winningPlan);
  const stats = isObject(part.executionStats) ? part.executionStats : null;
  const exec = stats && isObject(stats.executionStages) ? stats.executionStages : null;
  return {
    root: plan ? toStage(plan, exec) : null,
    totals: stats
      ? {
          nReturned: countText(stats.nReturned),
          executionTimeMillis: countText(stats.executionTimeMillis),
          totalDocsExamined: countText(stats.totalDocsExamined),
          totalKeysExamined: countText(stats.totalKeysExamined),
        }
      : null,
    pipeline,
  };
}

/**
 * A query plan (`mongo_explain`): the winning plan as a stage tree, each
 * stage with the index it uses and, with `executionStats`, the documents it
 * returned and its estimated time, plus the totals; or the raw output.
 * Output it cannot read is shown raw.
 */
export function ExplainView({ text }: { text: string }) {
  const { t } = useTranslation();
  const summary = useMemo(() => readExplain(text), [text]);
  const [raw, setRaw] = useState(false);
  const readable = summary?.root != null;
  const showRaw = raw || !readable;

  return (
    <div className="grid min-w-0 gap-2 text-sm">
      {readable ? (
        <div role="group" aria-label={t("mongo.result.view")} className="flex text-xs">
          <ToggleButton active={!raw} onClick={() => setRaw(false)}>
            {t("mongo.explain.plan")}
          </ToggleButton>
          <ToggleButton active={raw} onClick={() => setRaw(true)}>
            {t("mongo.explain.raw")}
          </ToggleButton>
        </div>
      ) : (
        <p className="text-muted-foreground">{t("mongo.explain.no_plan")}</p>
      )}
      {showRaw ? (
        <pre aria-label={t("mongo.explain.raw_output")} className="max-h-[60vh] overflow-auto rounded border bg-muted/40 p-2 font-mono text-xs whitespace-pre">
          {text}
        </pre>
      ) : (
        <>
          {summary.totals ? <Totals totals={summary.totals} /> : null}
          <ul role="tree" aria-label={t("mongo.explain.winning_plan")} className="max-h-[50vh] overflow-auto rounded border p-2 font-mono text-xs">
            <StageItem stage={summary.root!} />
          </ul>
          {summary.pipeline.length > 0 ? (
            <div className="grid gap-1">
              <p className="text-xs text-muted-foreground">{t("mongo.explain.pipeline")}</p>
              <ol className="list-inside list-decimal font-mono text-xs">
                {summary.pipeline.map((s, i) => (
                  <li key={i}>
                    <StageLine stage={s.stage} indexName={null} nReturned={s.nReturned} timeMs={s.timeMs} />
                  </li>
                ))}
              </ol>
            </div>
          ) : null}
        </>
      )}
    </div>
  );
}

function Totals({ totals }: { totals: ExplainTotals }) {
  const { t } = useTranslation();
  const lines = [
    totals.executionTimeMillis !== null ? t("mongo.explain.total_time", { ms: totals.executionTimeMillis }) : null,
    totals.nReturned !== null ? t("mongo.explain.total_returned", { count: totals.nReturned }) : null,
    totals.totalDocsExamined !== null ? t("mongo.explain.docs_examined", { count: totals.totalDocsExamined }) : null,
    totals.totalKeysExamined !== null ? t("mongo.explain.keys_examined", { count: totals.totalKeysExamined }) : null,
  ].filter((l): l is string => l !== null);
  return (
    <ul className="flex flex-wrap gap-x-4 text-xs text-muted-foreground">
      {lines.map((line) => (
        <li key={line}>{line}</li>
      ))}
    </ul>
  );
}

function StageItem({ stage }: { stage: PlanStage }) {
  return (
    <li role="treeitem" aria-expanded={stage.children.length > 0 ? true : undefined} aria-selected={false} className="py-0.5">
      <StageLine stage={stage.stage} indexName={stage.indexName} nReturned={stage.nReturned} timeMs={stage.timeMs} />
      {stage.children.length > 0 ? (
        <ul role="group" className="ml-4 border-l pl-2">
          {stage.children.map((child, i) => (
            <StageItem key={i} stage={child} />
          ))}
        </ul>
      ) : null}
    </li>
  );
}

function StageLine({ stage, indexName, nReturned, timeMs }: { stage: string; indexName: string | null; nReturned: string | null; timeMs: string | null }) {
  const { t } = useTranslation();
  return (
    <span className="inline-flex flex-wrap items-baseline gap-x-2">
      <span className="font-semibold">{stage}</span>
      {indexName !== null ? <span className="text-blue-700 dark:text-blue-300">{t("mongo.explain.index", { name: indexName })}</span> : null}
      {nReturned !== null ? <span className="text-muted-foreground">{t("mongo.explain.n_returned", { count: nReturned })}</span> : null}
      {timeMs !== null ? <span className="text-muted-foreground">{t("mongo.explain.stage_time", { ms: timeMs })}</span> : null}
    </span>
  );
}

function ToggleButton({ active, onClick, children }: { active: boolean; onClick: () => void; children: string }) {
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
