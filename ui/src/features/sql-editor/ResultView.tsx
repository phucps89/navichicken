import { type KeyboardEvent, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { qualifiedName, quoteIdent } from "@/features/grid/cellContent";
import { ExportMenu } from "@/features/grid/exportMenu";
import { type GridSorting, type GridSource, ResultGrid } from "@/features/grid/ResultGrid";
import { type GridSort, nextSort } from "@/features/grid/sorting";
import { useResultRows } from "@/features/grid/useResultRows";
import type { PendingEdits } from "@/features/table-data/editState";
import { EditBar, useGridEdits } from "@/features/table-data/useGridEdits";
import type { ColumnMeta_Serialize, DataSourceKind, IpcValue, TableRef_Serialize } from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { handleShortcuts, isTextTarget } from "@/lib/shortcuts";
import { commands } from "@/ipc/bindings";
import type { ResultSet } from "./runModel";

/**
 * One result set of a run in the data grid: rows load in blocks as it
 * scrolls, export writes the whole buffer, and a result over one table with
 * its key (`editable_table`) can be edited like the table data tab. Applied
 * changes do not change the buffered result, so after an apply the result
 * is read-only (its rows are no longer what the table holds): run the query
 * again to see them and keep editing. Header clicks sort the whole buffer
 * on the backend (`sort_result`; not while changes are pending: they
 * address rows by position until applied).
 *
 * The view is unmounted while another result tab is shown: the sort the
 * backend holds (`sorted`, kept by the owner from `onSorted`) is where it
 * starts again, so its rows, header and order generation match the backend;
 * so are its pending edits and whether an apply made it read-only (`edits`,
 * kept from `onEdits`).
 */
export function ResultView({
  result,
  connId,
  kind,
  readOnly,
  sorted,
  onSorted,
  edits: kept,
  onEdits,
}: {
  result: ResultSet;
  connId: string | null;
  kind: DataSourceKind;
  /** The connection is read-only: never editable. */
  readOnly: boolean;
  /** The result's latest sort on the backend, if any (from `onSorted`). */
  sorted?: ResultSortState;
  /** A sort was applied on the backend (also after this view was unmounted). */
  onSorted?: (state: ResultSortState) => void;
  /** The result's edit state when this view was last unmounted (from `onEdits`). */
  edits?: ResultEditState;
  /** The edit state changed: kept for when the view is mounted again. */
  onEdits?: (state: ResultEditState) => void;
}) {
  const { t } = useTranslation();
  const errorText = useErrorText();
  const view = result.view;
  const rows = useResultRows(view.result_id, view.total_buffered, sorted?.firstPage ?? view.first_page);
  const [notice, setNotice] = useState<string | null>(kept?.notice ?? null);
  // The order of the rows rendered: the backend's generation of it (0, then
  // each applied sort's) and the sort it is. Copies and cell opens name the
  // generation, so a sort landing before the grid shows it makes them fail
  // (`run.result_reordered`) instead of reading other rows.
  const [order, setOrder] = useState<{ generation: number; by: GridSort[] }>(() => ({
    generation: sorted?.generation ?? 0,
    by: sorted?.by ?? [],
  }));
  const { generation, by: sortBy } = order;
  const [sortError, setSortError] = useState<unknown>(null);
  // Set by an apply: the buffered rows are stale from then on.
  const [stale, setStale] = useState(kept?.stale ?? false);
  const table = view.editable_table;
  const editable = table !== null && view.key_columns.length > 0 && connId !== null && !readOnly && !stale;
  const gridEdits = useGridEdits(
    editable ? { connId, table, only: view.from_only } : null,
    { keyColumns: view.key_columns, sourceColumns: view.source_columns, original: rows.row },
    (n) => {
      setStale(true);
      setNotice(t("edit.applied_rerun", { count: n }));
    },
    kept?.pending,
  );
  // Kept by the owner, for when this view is mounted again.
  const pendingEdits = gridEdits.state;
  useEffect(() => onEdits?.({ pending: pendingEdits, stale, notice }), [onEdits, pendingEdits, stale, notice]);
  const source: GridSource = useMemo(
    () => ({
      key: view.result_id,
      columns: view.columns,
      rowCount: view.total_buffered,
      row: rows.row,
      requestRows: rows.requestRows,
      fetchFull: (i, col) => call(commands.fetchCell(view.result_id, i, col, generation)),
      copyParts: (rowIndexes) => [{ result_id: view.result_id, rows: rowIndexes, generation }],
      // The editable table, else the one table every column comes from; else unknown (a placeholder).
      insertTable: table ?? commonSourceTable(view.columns),
    }),
    [view, rows.row, rows.requestRows, table, generation],
  );
  const resetRows = rows.reset;
  // One sort at a time: clicks while one runs queue the latest wanted sort,
  // sent when it returns, so the backend's order, the rows and the header
  // always end on the last click.
  const sortRun = useRef<{ wanted: GridSort[]; shown: GridSort[]; running: boolean; queued: boolean }>({
    wanted: sorted?.by ?? [],
    shown: sorted?.by ?? [],
    running: false,
    queued: false,
  });
  // A sort started before this view was mounted (by its previous mount)
  // landed since: show it, as the backend now holds it.
  useEffect(() => {
    if (!sorted || sorted.generation <= generation || sortRun.current.running) return;
    sortRun.current.wanted = sorted.by;
    sortRun.current.shown = sorted.by;
    resetRows(sorted.firstPage);
    setOrder({ generation: sorted.generation, by: sorted.by });
  }, [sorted, generation, resetRows]);
  const runSort = (next: GridSort[]) => {
    const run = sortRun.current;
    run.running = true;
    const done = () => {
      run.running = false;
      if (!run.queued) return false;
      run.queued = false;
      runSort(run.wanted);
      return true;
    };
    call(commands.sortResult(view.result_id, next.map((s) => ({ column: s.col, desc: s.desc })))).then(
      (answer) => {
        // A later click is waiting: its sort replaces this one.
        if (done()) return;
        run.shown = next;
        resetRows(answer.first_page);
        setOrder({ generation: answer.generation, by: next });
        onSorted?.({ generation: answer.generation, by: next, firstPage: answer.first_page });
      },
      (e: unknown) => {
        if (done()) return;
        // The backend keeps the order shown: the next click starts from it.
        run.wanted = run.shown;
        setSortError(e);
      },
    );
  };
  const sorting: GridSorting = {
    by: sortBy,
    disabledHint: gridEdits.pending > 0 ? t("table_data.pending_first") : null,
    onChange: (_next, { col, multi }) => {
      const run = sortRun.current;
      // From the latest requested sort (a double click: ascending, then descending).
      run.wanted = nextSort(run.wanted, col, multi);
      setSortError(null);
      if (run.running) run.queued = true;
      else runSort(run.wanted);
    },
  };
  const sourceTable = table ?? view.columns[0]?.source_table ?? null;
  const tableName = sourceTable ? qualifiedName(sourceTable, kind) : quoteIdent("result", kind);
  const readOnlyReason = table && readOnly ? "safety.read_only_blocked" : view.read_only_reason;

  // Grid shortcuts while focus is in this result (the editor keeps ⌘S for
  // saving the query: its keys never reach here).
  const onKeyDownCapture = (e: KeyboardEvent<HTMLDivElement>) => {
    if (!gridEdits.editing || isTextTarget(e.target)) return;
    handleShortcuts(e, {
      "grid.apply": () => (gridEdits.pending > 0 ? gridEdits.start() : setNotice(t("edit.nothing_to_apply"))),
      "grid.discard": gridEdits.requestDiscard,
    });
  };

  return (
    <div className="flex h-full min-h-0 flex-col" onKeyDownCapture={onKeyDownCapture}>
      <EditBar edits={gridEdits} readOnlyReason={readOnlyReason} notice={notice} />
      <div className="min-h-0 flex-1">
        <ResultGrid
          source={source}
          kind={kind}
          tableName={tableName}
          editing={gridEdits.editing}
          label={t("results.result_n", { n: result.n })}
          sorting={sorting}
        />
      </div>
      <div className="flex items-center gap-2 border-t px-2 py-0.5 text-xs text-muted-foreground">
        <span>
          {t("results.footer", { statement: result.statement, count: view.total_buffered, ms: view.elapsed_ms })}
          {view.truncated ? ` · ${t("results.truncated")}` : null}
          {view.truncated && sortBy.length > 0 ? ` · ${t("results.sorted_loaded_only", { count: view.total_buffered })}` : null}
        </span>
        {sortError ? (
          <span role="alert" className="text-destructive">
            {errorText(sortError)}
          </span>
        ) : null}
        {rows.error ? (
          <span role="alert" className="text-destructive">
            {errorText(rows.error)}
          </span>
        ) : null}
        <span className="ml-auto">
          <ExportMenu resultId={view.result_id} baseName={sourceTable?.name ?? t("grid.export.default_name", { n: result.n })} />
        </span>
      </div>
    </div>
  );
}

/** The table all `columns` were read from, or `null` (expressions, joins). */
function commonSourceTable(columns: ColumnMeta_Serialize[]): TableRef_Serialize | null {
  const first = columns[0]?.source_table ?? null;
  if (!first) return null;
  const same = (t: TableRef_Serialize | null) =>
    t !== null && t.database === first.database && (t.schema ?? null) === (first.schema ?? null) && t.name === first.name;
  return columns.every((c) => same(c.source_table)) ? first : null;
}

/** A result's sort as the backend holds it: kept by the owner while the view is unmounted. */
export interface ResultSortState {
  /** The backend's generation of the order (`SortedResult.generation`). */
  generation: number;
  by: GridSort[];
  /** The first page in that order. */
  firstPage: IpcValue[][];
}

/** A result's edit state: kept by the owner while the view is unmounted. */
export interface ResultEditState {
  pending: PendingEdits;
  /** An apply made the buffered rows stale: read-only until run again. */
  stale: boolean;
  /** The message after the last apply (why it is read-only). */
  notice: string | null;
}
