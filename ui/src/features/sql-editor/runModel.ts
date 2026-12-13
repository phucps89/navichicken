import type {
  ConfirmItem_Serialize,
  IpcError_Serialize,
  StatementResults_Serialize,
  StatementResultView_Serialize,
} from "@/ipc/bindings";

export type RowsView = Extract<StatementResultView_Serialize, { kind: "rows" }>;

/** One "Result N" tab: a result set of statement `statement` (1-based). */
export interface ResultSet {
  n: number;
  statement: number;
  view: RowsView;
}

/** One line of the Messages tab; translated when shown. Statement numbers are 1-based. */
export type Message =
  | { kind: "rows"; statement: number; rows: number; ms: number; truncated: boolean }
  | { kind: "affected"; statement: number; rows: number; ms: number; lastInsertId: number | null }
  | { kind: "error"; statement: number | null; error: unknown; ms: number | null }
  | { kind: "warning"; error: IpcError_Serialize }
  | { kind: "blocked"; statement: number; code: string }
  | { kind: "confirm_cancelled" }
  /** The tab's session changed while a confirmation was shown: it was dropped. */
  | { kind: "confirm_expired" }
  | { kind: "done"; statements: number; ms: number; inTransaction: boolean };

/** What the result panel shows for the last run. */
export interface RunState {
  running: boolean;
  results: ResultSet[];
  messages: Message[];
  /** Statements the safety gate asks to confirm before they run (nothing ran yet). */
  confirm: ConfirmItem_Serialize[] | null;
}

export const IDLE: RunState = { running: false, results: [], messages: [], confirm: null };

/** Result tabs and messages for the statements a run finished, in order. */
export function summarize(statements: StatementResults_Serialize[]): Pick<RunState, "results" | "messages"> {
  const results: ResultSet[] = [];
  const messages: Message[] = [];
  for (const s of statements) {
    const statement = s.index + 1;
    for (const view of s.results) {
      switch (view.kind) {
        case "rows":
          results.push({ n: results.length + 1, statement, view });
          messages.push({
            kind: "rows",
            statement,
            rows: view.total_buffered,
            ms: view.elapsed_ms,
            truncated: view.truncated,
          });
          break;
        case "affected":
          messages.push({
            kind: "affected",
            statement,
            rows: view.rows,
            ms: view.elapsed_ms,
            lastInsertId: view.last_insert_id,
          });
          break;
        case "error":
          messages.push({ kind: "error", statement, error: view.error, ms: view.elapsed_ms });
          break;
      }
    }
  }
  return { results, messages };
}

/** Total time of the statements a run finished. */
export function totalMs(statements: StatementResults_Serialize[]): number {
  return statements.reduce((sum, s) => sum + s.results.reduce((a, r) => a + r.elapsed_ms, 0), 0);
}

/** Result ids held by the backend for these result tabs (released before the next run). */
export function resultIds(results: ResultSet[]): string[] {
  return results.map((r) => r.view.result_id);
}
