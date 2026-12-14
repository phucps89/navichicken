import "@glideapps/glide-data-grid/dist/index.css";
import {
  CompactSelection,
  type DataEditorProps,
  DataEditor,
  type DataEditorRef,
  type GridSelection,
  type DrawCellCallback,
  type DrawHeaderCallback,
  type GridCell,
  GridCellKind,
  type GridColumn,
  type Item,
} from "@glideapps/glide-data-grid";
import {
  type KeyboardEvent as ReactKeyboardEvent,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { useTranslation } from "react-i18next";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  type CellInput,
  type ColumnMeta_Serialize,
  type CopyFormat,
  type CopyPart,
  commands,
  type DataSourceKind,
  type FindMatch,
  type FindPart,
  type IpcFullValue,
  type IpcValue,
  type TableRef_Serialize,
} from "@/ipc/bindings";
import { call, useErrorText } from "@/ipc/client";
import { writeClipboardLater } from "@/lib/clipboard";
import type { EditAction, PendingEdits, RowRef } from "@/features/table-data/editState";
import { dialogOpen, handleShortcuts, isTextTarget } from "@/lib/shortcuts";
import { CellViewer, type ViewerTarget } from "./CellViewer";
import { FindBar } from "./FindBar";
import { DARK_THEME, markerTheme, markerWidth } from "./gridTheme";
import { drawSortIndicator, type GridSort, nextSort, nextSortAction, SORT_INDICATOR_WIDTH } from "./sorting";
import { temporalKind } from "./temporal";
import { isPreview, NULL_TEXT_COLOR, opensInViewer, rowsToInsert, rowsToTsv, toGridCell } from "./cellContent";
import { useGridFind } from "./useGridFind";

/** Where the grid's rows come from. Rows of the result are indexed from 0. */
export interface GridSource {
  /** Identifies the data (a result id): cached full values are keyed by it. */
  key: string;
  columns: ColumnMeta_Serialize[];
  /** Rows of the result (known, or loaded so far). */
  rowCount: number;
  /** A row, or `undefined` while it is not loaded yet. */
  row: (index: number) => IpcValue[] | undefined;
  /** The grid shows rows `start..=end`: load what is missing. */
  requestRows: (start: number, end: number) => void;
  /** The whole value of a cell (`fetch_cell`). */
  fetchFull: (index: number, col: number) => Promise<IpcFullValue>;
  /** More rows exist than are loaded (selecting all selects the loaded ones). */
  partial?: boolean;
  /**
   * Where rows live in the backend's buffered results, for copying their
   * full values (`copy_rows`); without it, copies use the loaded values.
   */
  copyParts?: (rows: number[]) => CopyPart[];
  /**
   * The table copied `INSERT` statements name (in the grid's dialect);
   * `null` writes the placeholder `table_name`. Set (with `copyParts`):
   * INSERT copies use the full values too.
   */
  insertTable?: TableRef_Serialize | null;
  /**
   * The backend's buffered results holding the rows, in the order the grid
   * shows (`find_in_results`): with it, ⌘/Ctrl+F opens the find bar.
   */
  findParts?: FindPart[];
}

/** Sorting by clicking column headers (the owner sorts and passes `by` back). */
export interface GridSorting {
  by: GridSort[];
  /**
   * A header was clicked: `next` is the sort after it, from `by`. An owner
   * whose sort takes a while may compute its own from the click instead
   * (`nextSort` over the latest sort it requested).
   */
  onChange: (next: GridSort[], click: { col: number; multi: boolean }) => void;
  /** Why headers cannot sort right now (e.g. pending edits); `null` when they can. */
  disabledHint: string | null;
}

/** Editing, when the result can be edited. */
export interface GridEditing {
  state: PendingEdits;
  dispatch: (action: EditAction) => void;
}

const NO_SELECTION: GridSelection = { columns: CompactSelection.empty(), rows: CompactSelection.empty() };

/** Rows covered by the selection (whole rows and cell ranges), ascending. */
export function selectedRows(selection: GridSelection, total: number): number[] {
  const rows = new Set<number>(selection.rows.toArray());
  const ranges = selection.current ? [selection.current.range, ...selection.current.rangeStack] : [];
  for (const r of ranges) {
    for (let y = r.y; y < r.y + r.height; y++) rows.add(y);
  }
  return [...rows].filter((r) => r >= 0 && r < total).sort((a, b) => a - b);
}

interface Menu {
  x: number;
  y: number;
  col: number;
  row: number;
}

const COLORS = {
  light: { edited: "#fef9c3", inserted: "#dcfce7", deleted: "#9ca3af", match: "#fde68a", currentMatch: "#fb923c" },
  dark: { edited: "#422006", inserted: "#052e16", deleted: "#6b7280", match: "#713f12", currentMatch: "#c2410c" },
};


function subscribeDark(onChange: () => void) {
  const observer = new MutationObserver(onChange);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
  return () => observer.disconnect();
}

/** Follows the app theme (`dark` class on `<html>`). */
export function useDark(): boolean {
  return useSyncExternalStore(subscribeDark, () => document.documentElement.classList.contains("dark"));
}

/** A typed value as a cell (pending change or added row). */
function inputCell(value: CellInput | undefined, defaultLabel: string): GridCell {
  if (!value) {
    return {
      kind: GridCellKind.Text,
      data: "",
      displayData: defaultLabel,
      allowOverlay: true,
      readonly: false,
      themeOverride: { textDark: NULL_TEXT_COLOR },
    };
  }
  if (value.t === "null") return toGridCell({ t: "null" }, { editable: true });
  return { kind: GridCellKind.Text, data: value.v, displayData: value.v, allowOverlay: true, readonly: false, copyData: value.v };
}

/**
 * A result in Glide Data Grid (canvas: smooth with hundreds of thousands of
 * rows). Rows load in blocks as the grid scrolls. Cells copy with ⌘/Ctrl+C
 * (tab-separated); the context menu copies a cell, rows as TSV or as
 * `INSERT` statements (clipboard only, never run), and opens the full value
 * of a preview (also on double-click / Enter).
 *
 * Whole rows are selected in the row-number margin (click; ⌘/Ctrl+click
 * toggles; Shift+click or dragging selects a range; the corner or ⌘/Ctrl+A
 * selects every loaded row; Escape clears). Selected rows copy with
 * ⌘/Ctrl+C (tab-separated), as `INSERT` with ⌘/Ctrl+Shift+C, and (when
 * editing) are marked deleted with ⌘⌫ / Ctrl+Delete (`SHORTCUTS`); the
 * context menu of a selected row offers the same.
 *
 * With `editing`, cells are edited in place (pending changes have a light
 * yellow background), rows can be added (green) or deleted (struck through)
 * and changes reverted; nothing is sent until the owner applies them.
 *
 * With `source.findParts`, ⌘/Ctrl+F opens the find bar above the grid: it
 * searches every buffered row on the backend (`useGridFind`), highlights
 * the matching cells on screen (the current one stronger) and scrolls to
 * and selects the current match. Pending changes are not searched.
 */
export function ResultGrid({
  source,
  kind,
  tableName,
  editing,
  label,
  sorting = null,
}: {
  source: GridSource;
  kind: DataSourceKind;
  /** Quoted table name for "copy as INSERT". */
  tableName: string;
  editing: GridEditing | null;
  label: string;
  /** Header clicks sort (asc → desc → none; Shift adds a column). */
  sorting?: GridSorting | null;
}) {
  const { t } = useTranslation();
  const dark = useDark();
  const colors = dark ? COLORS.dark : COLORS.light;
  const [menu, setMenu] = useState<Menu | null>(null);
  const [viewer, setViewer] = useState<{ target: ViewerTarget; row: RowRef; col: number; original?: IpcValue } | null>(null);
  const [widths, setWidths] = useState<Record<number, number>>({});
  const [selection, setSelection] = useState<GridSelection>(NO_SELECTION);
  const [copyError, setCopyError] = useState<unknown>(null);
  // The last INSERT copy named the placeholder table.
  const [insertNote, setInsertNote] = useState(false);
  const errorText = useErrorText();
  const edits = editing?.state;
  const inserted = edits?.inserts.length ?? 0;
  const total = source.rowCount + inserted;
  const lengthLabel = useCallback((n: number) => t("grid.length", { count: n }), [t]);
  const gridRef = useRef<DataEditorRef>(null);
  const revealMatch = useCallback((m: FindMatch) => {
    setSelection({
      columns: CompactSelection.empty(),
      rows: CompactSelection.empty(),
      current: { cell: [m.col, m.row], range: { x: m.col, y: m.row, width: 1, height: 1 }, rangeStack: [] },
    });
    gridRef.current?.scrollTo(m.col, m.row, "both", 0, 0, { hAlign: "center", vAlign: "center" });
  }, []);
  const find = useGridFind(source.findParts, source.columns.length, revealMatch);
  // Bumped by every ⌘/Ctrl+F: the find bar focuses its text again.
  const [findFocus, setFindFocus] = useState(0);
  const openFind = () => {
    find.show();
    setFindFocus((n) => n + 1);
  };
  const closeFind = () => {
    find.close();
    gridRef.current?.focus();
  };
  const markOf = find.markOf;
  const defaultLabel = t("grid.default");

  const columns: GridColumn[] = useMemo(
    () =>
      source.columns.map((c, i) => ({
        id: String(i),
        title: c.name,
        width: widths[i] ?? Math.min(320, Math.max(80, c.name.length * 9 + 32)) + (sorting ? SORT_INDICATOR_WIDTH : 0),
      })),
    [source.columns, widths, sorting],
  );

  const [hoveredHeader, setHoveredHeader] = useState<number | null>(null);
  const sortBy = sorting?.by;
  const sortOf = useCallback(
    (col: number) => {
      const i = sortBy?.findIndex((s) => s.col === col) ?? -1;
      return i < 0 || !sortBy ? null : { desc: sortBy[i]!.desc, position: sortBy.length > 1 ? i + 1 : null };
    },
    [sortBy],
  );
  const drawHeader: DrawHeaderCallback = useCallback(
    (args, drawContent) => {
      drawContent();
      if (!sorting) return;
      drawSortIndicator(args.ctx, args.rect, sortOf(args.columnIndex), args.isHovered && !sorting.disabledHint, args.theme.textHeader);
    },
    [sorting, sortOf],
  );
  /** A header click (or Enter / Space on its sort button): sorts, unless disabled. */
  const sortColumn = (col: number, multi: boolean) => {
    if (!sorting || sorting.disabledHint) return;
    sorting.onChange(nextSort(sorting.by, col, multi), { col, multi });
  };
  const sortTooltip = (col: number): string => {
    if (!sorting) return "";
    if (sorting.disabledHint) return sorting.disabledHint;
    const action = nextSortAction(sorting.by, col);
    const label = action === "asc" ? t("grid.sort_asc") : action === "desc" ? t("grid.sort_desc") : t("grid.sort_clear");
    return `${label} · ${t("grid.sort_multi_hint")}`;
  };

  const refOf = useCallback(
    (row: number): RowRef =>
      row < source.rowCount ? { kind: "existing", index: row } : { kind: "new", index: row - source.rowCount },
    [source.rowCount],
  );

  /** Editable date / time columns are edited in the viewer, with the picker. */
  const temporalOf = useCallback(
    (col: number) => (editing ? temporalKind(source.columns[col]?.db_type ?? "") : null),
    [editing, source.columns],
  );

  const cellContent = useCallback(
    ([col, row]: Item): GridCell => {
      if (row >= source.rowCount) {
        const cell = inputCell(edits?.inserts[row - source.rowCount]?.get(col), defaultLabel);
        return { ...cell, themeOverride: { ...cell.themeOverride, bgCell: colors.inserted } };
      }
      const values = source.row(row);
      const value = values?.[col];
      if (!value) return { kind: GridCellKind.Loading, allowOverlay: false };
      if (edits?.deletes.has(row)) {
        const cell = toGridCell(value, { lengthLabel });
        return { ...cell, themeOverride: { ...cell.themeOverride, textDark: colors.deleted } } as GridCell;
      }
      const pending = edits?.updates.get(row)?.cells.get(col);
      if (pending) {
        const cell = inputCell(pending, defaultLabel);
        return { ...cell, themeOverride: { ...cell.themeOverride, bgCell: colors.edited } };
      }
      return toGridCell(value, { editable: editing !== null, lengthLabel });
    },
    [source, edits, editing, colors, lengthLabel, defaultLabel],
  );

  const getCellContent = useCallback(
    (item: Item): GridCell => {
      let cell = cellContent(item);
      // No in-place text editor for date / time cells: activating one opens the picker.
      if (temporalOf(item[0]) && cell.kind === GridCellKind.Text) cell = { ...cell, allowOverlay: false, cursor: "pointer" };
      const mark = markOf(item[0], item[1]);
      if (!mark) return cell;
      return { ...cell, themeOverride: { ...cell.themeOverride, bgCell: mark === "current" ? colors.currentMatch : colors.match } } as GridCell;
    },
    [cellContent, temporalOf, markOf, colors],
  );

  const drawCell: DrawCellCallback = useCallback(
    (args, drawContent) => {
      drawContent();
      if (!edits?.deletes.has(args.row) || args.row >= source.rowCount) return;
      const { ctx, rect } = args;
      ctx.save();
      ctx.strokeStyle = colors.deleted;
      ctx.beginPath();
      ctx.moveTo(rect.x + 4, rect.y + rect.height / 2);
      ctx.lineTo(rect.x + rect.width - 4, rect.y + rect.height / 2);
      ctx.stroke();
      ctx.restore();
    },
    [edits, source.rowCount, colors],
  );

  const original = useCallback((row: number, col: number) => (row < source.rowCount ? source.row(row)?.[col] : undefined), [source]);

  const openViewer = useCallback(
    (col: number, row: number, edit: boolean) => {
      const ref = refOf(row);
      const value = original(row, col) ?? { t: "null" as const };
      const pending =
        ref.kind === "new" ? edits?.inserts[ref.index]?.get(col) : edits?.updates.get(ref.index)?.cells.get(col);
      const deleted = ref.kind === "existing" && edits?.deletes.has(ref.index);
      setViewer({
        row: ref,
        col,
        original: ref.kind === "existing" ? value : undefined,
        target: {
          key: `${source.key}:${row}:${col}`,
          column: source.columns[col]?.name ?? "",
          value,
          pending,
          load: ref.kind === "existing" ? () => source.fetchFull(row, col) : undefined,
          editable: edit && editing !== null && !deleted,
          temporal: temporalOf(col),
        },
      });
    },
    [refOf, original, edits, source, editing, temporalOf],
  );

  const onCellEdited: DataEditorProps["onCellEdited"] = useCallback(
    ([col, row]: Item, value: { kind: GridCellKind; data?: unknown }) => {
      if (!editing || value.kind !== GridCellKind.Text || typeof value.data !== "string") return;
      const before = original(row, col);
      // Binary values, an empty text over NULL or a non-text value (Delete
      // key): the reducer ignores them.
      editing.dispatch({ type: "edit", row: refOf(row), col, value: { t: "text", v: value.data }, original: before });
    },
    [editing, original, refOf],
  );

  const rowsFor = (rows: number[]) => rows.map((r) => source.row(r)).filter((r): r is IpcValue[] => r !== undefined);
  const copy = (text: string) => void navigator.clipboard.writeText(text);
  const menuValue = menu ? original(menu.row, menu.col) : undefined;
  const menuRef = menu ? refOf(menu.row) : null;
  const menuDeleted = menuRef?.kind === "existing" && edits?.deletes.has(menuRef.index);

  /** ⌘/Ctrl+Backspace (Ctrl+Delete): marks the selected rows deleted (added rows go away). */
  const deleteSelected = () => {
    if (!editing) return;
    const refs = selectedRows(selection, total).map(refOf);
    const existing = refs.filter((r) => r.kind === "existing" && !edits?.deletes.has(r.index));
    // Added rows from the last, so the indexes of the others stay valid.
    const added = refs.filter((r) => r.kind === "new").reverse();
    for (const row of [...existing, ...added]) editing.dispatch({ type: "deleteRow", row });
  };
  /** Rows as INSERT statements (clipboard only, never run): full values from the backend when it has them. */
  const copyRowsAsInsert = (indexes: number[]) => {
    if (source.copyParts && source.insertTable !== undefined) {
      copyAs("Insert", indexes, null);
      return;
    }
    const rows = rowsFor(indexes);
    if (rows.length > 0) copy(rowsToInsert(tableName, source.columns.map((c) => c.name), rows, kind));
  };
  /** ⌘/Ctrl+Shift+C: the selected rows of the result as INSERT statements. */
  const copySelectedAsInsert = () => copyRowsAsInsert(selectedRows(selection, source.rowCount));
  /**
   * Whether `rows` (in `cols`, else in any column) include added rows or
   * pending changes: the backend and the loaded rows have only the
   * original values, so such copies take the values the grid shows.
   */
  const touchesPending = (rows: number[], cols: number[] | null) =>
    rows.some((row) => {
      if (row >= source.rowCount) return true;
      const cells = edits?.updates.get(row)?.cells;
      return cells !== undefined && (cols ? cols.some((c) => cells.has(c)) : cells.size > 0);
    });
  /** A row as the grid shows it: pending changes over the loaded values; added rows as typed. */
  const shownRow = (row: number): IpcValue[] | undefined => {
    const typed = (v: CellInput | undefined): IpcValue => (v?.t === "text" ? { t: "text", v: v.v } : { t: "null" });
    if (row >= source.rowCount) {
      const added = edits?.inserts[row - source.rowCount];
      return source.columns.map((_, c) => typed(added?.get(c)));
    }
    const cells = edits?.updates.get(row)?.cells;
    return source.row(row)?.map((v, c) => (cells?.has(c) ? typed(cells.get(c)) : v));
  };
  /**
   * ⌘/Ctrl+C on a cell range (or one cell): its full values as TSV through
   * the backend. A range touching added rows or pending changes keeps the
   * grid's own copy (the backend has only the original values).
   */
  const rangeCopy = (): (() => void) | undefined => {
    const r = selection.current?.range;
    if (!r || !source.copyParts) return undefined;
    const rows = Array.from({ length: r.height }, (_, i) => r.y + i);
    const cols = Array.from({ length: r.width }, (_, i) => r.x + i);
    return touchesPending(rows, cols) ? undefined : () => copyAs("Tsv", rows, cols);
  };
  /**
   * ⌘/Ctrl+C with whole rows selected: as the range above, selected rows
   * with added rows or pending changes keep the grid's own copy (which
   * copies what it shows).
   */
  const rowsCopy = (): (() => void) | undefined =>
    touchesPending(selectedRows(selection, total), null) ? undefined : () => copySelectedRows();
  /**
   * Rows (and optionally only some columns) as TSV / CSV / JSON, from the
   * backend's full values (`copy_rows`) when the source has them, else (TSV
   * only) from the loaded values.
   */
  const copyAs = (format: CopyFormat, rows: number[], cols: number[] | null, header = false) => {
    const existing = rows.filter((r) => r < source.rowCount);
    if (existing.length === 0) return;
    setCopyError(null);
    setInsertNote(false);
    if (source.copyParts) {
      const target = format === "Insert" ? { kind, table: source.insertTable ?? null } : null;
      writeClipboardLater(call(commands.copyRows(source.copyParts(existing), cols, format, header, target))).then(
        () => setInsertNote(format === "Insert" && target?.table == null),
        setCopyError,
      );
      return;
    }
    const pick = (row: IpcValue[]) => (cols ? cols.map((c) => row[c] ?? { t: "null" as const }) : row);
    const names = source.columns.map((c) => c.name);
    copy(rowsToTsv(rowsFor(existing).map(pick), header ? (cols ? cols.map((c) => names[c] ?? "") : names) : undefined));
  };
  /**
   * The selected rows, tab-separated (optionally with the column names).
   * With added rows or pending changes among them: the values shown.
   */
  const copySelectedRows = (withHeader = false) => {
    const rows = selectedRows(selection, total);
    if (!touchesPending(rows, null)) {
      copyAs("Tsv", rows, null, withHeader);
      return;
    }
    const shown = rows.map(shownRow).filter((r): r is IpcValue[] => r !== undefined);
    setCopyError(null);
    setInsertNote(false);
    copy(rowsToTsv(shown, withHeader ? source.columns.map((c) => c.name) : undefined));
  };
  /** The cell range under the context menu (or just its cell): rows and columns. */
  const menuRange = (): { rows: number[]; cols: number[] } | null => {
    if (!menu) return null;
    const r = selection.current?.range;
    const inside = r && menu.col >= r.x && menu.col < r.x + r.width && menu.row >= r.y && menu.row < r.y + r.height;
    if (!inside) return { rows: [menu.row], cols: [menu.col] };
    return {
      rows: Array.from({ length: r.height }, (_, i) => r.y + i),
      cols: Array.from({ length: r.width }, (_, i) => r.x + i),
    };
  };
  /** The corner or ⌘/Ctrl+A: every loaded row. */
  const selectAllRows = () =>
    setSelection({ columns: CompactSelection.empty(), rows: CompactSelection.fromSingleSelection([0, total]), current: undefined });

  // Dragging down the margin: the press on a marker anchors a row range.
  const pressed = useRef(false);
  const dragAnchor = useRef<number | null>(null);
  useEffect(() => {
    const up = () => {
      pressed.current = false;
      dragAnchor.current = null;
    };
    window.addEventListener("pointerup", up);
    return () => window.removeEventListener("pointerup", up);
  }, []);
  const onSelectionChange = (next: GridSelection) => {
    setSelection(next);
    // A marker click (whole row, no cell) while the button is down starts a drag.
    dragAnchor.current = pressed.current && next.current === undefined && next.rows.length === 1 ? (next.rows.first() ?? null) : null;
  };
  const rowsSelected = selection.rows.length;
  const notLoaded =
    source.partial || selection.rows.toArray().some((r) => r < source.rowCount && source.row(r) === undefined);
  const menuOnSelectedRows = menu !== null && rowsSelected > 0 && selection.rows.hasIndex(menu.row);

  return (
    <div
      className="relative flex h-full flex-col"
      aria-label={label}
      role="region"
      title={sorting && hoveredHeader !== null ? sortTooltip(hoveredHeader) : undefined}
      onKeyDownCapture={(e) => {
        if (isTextTarget(e.target)) return;
        // Escape in the grid closes the find bar (not from a menu or dialog rendered elsewhere).
        if (e.key === "Escape" && find.open && e.currentTarget.contains(e.target as Node) && !dialogOpen()) closeFind();
        handleShortcuts(e, {
          "grid.find": source.findParts ? openFind : undefined,
          "grid.delete_rows": editing ? deleteSelected : undefined,
          "grid.copy_insert": copySelectedAsInsert,
          // Whole rows, else the cell range: full values as TSV.
          "grid.copy_rows": rowsSelected > 0 ? rowsCopy() : rangeCopy(),
          "grid.select_all": selectAllRows,
        });
      }}
      onPointerDownCapture={() => {
        pressed.current = true;
      }}
    >
      {find.open ? (
        <FindBar
          find={find}
          columns={source.columns.map((c) => c.name)}
          focusToken={findFocus}
          partial={source.partial === true}
          pendingEdits={edits !== undefined && (edits.updates.size > 0 || edits.inserts.length > 0 || edits.deletes.size > 0)}
          onClose={closeFind}
        />
      ) : null}
      <div className="relative min-h-0 flex-1">
        <DataEditor
          ref={gridRef}
          gridSelection={selection}
          onGridSelectionChange={onSelectionChange}
          rowSelect="multi"
          rowSelectionMode="auto"
          // ⌘/Ctrl+A selects rows (handled above), not a cell range.
          keybindings={{ selectAll: false }}
          onMouseMove={(args) => {
            const anchor = dragAnchor.current;
            if (anchor === null || (args.buttons & 1) === 0 || args.kind !== "cell") return;
            const row = args.location[1];
            setSelection({
              columns: CompactSelection.empty(),
              rows: CompactSelection.fromSingleSelection([Math.min(anchor, row), Math.max(anchor, row) + 1]),
              current: undefined,
            });
          }}
          columns={columns}
          rows={total}
          getCellContent={getCellContent}
          getCellsForSelection
          onCellEdited={onCellEdited}
          onCellActivated={([col, row]) => {
            const value = original(row, col);
            if ((value && opensInViewer(value)) || temporalOf(col)) openViewer(col, row, true);
          }}
          onCellContextMenu={([col, row], event) => {
            event.preventDefault();
            // On the margin: the row is selected first (its menu acts on the selection).
            if (col < 0 && !selection.rows.hasIndex(row)) {
              setSelection({ columns: CompactSelection.empty(), rows: CompactSelection.fromSingleSelection(row), current: undefined });
            }
            setMenu({ x: event.bounds.x + event.localEventX, y: event.bounds.y + event.localEventY, col: Math.max(0, col), row });
          }}
          onVisibleRegionChanged={(range) => source.requestRows(range.y, range.y + range.height)}
          onColumnResize={(_column, width, index) => setWidths((w) => ({ ...w, [index]: width }))}
          drawCell={drawCell}
          drawHeader={sorting ? drawHeader : undefined}
          onHeaderClicked={(col, event) => {
            if (!sorting || sorting.disabledHint) return;
            // Sorting instead of selecting the column.
            event.preventDefault();
            sortColumn(col, event.shiftKey);
          }}
          onItemHovered={(args) => setHoveredHeader(args.kind === "header" ? args.location[0] : null)}
          rowMarkers={{ kind: "clickable-number", width: markerWidth(total), theme: markerTheme(dark) }}
          smoothScrollX
          smoothScrollY
          width="100%"
          height="100%"
          theme={dark ? DARK_THEME : undefined}
        />
      </div>
      {copyError ? (
        <p
          role="alert"
          className="absolute right-1 bottom-1 max-w-[60%] rounded border border-destructive bg-popover px-1.5 py-0.5 text-xs text-destructive shadow-sm"
          onClick={() => setCopyError(null)}
        >
          {errorText(copyError)}
        </p>
      ) : null}
      {insertNote ? (
        <p
          role="note"
          className="absolute right-1 bottom-1 max-w-[60%] rounded border bg-popover px-1.5 py-0.5 text-xs text-popover-foreground shadow-sm"
          onClick={() => setInsertNote(false)}
        >
          {t("grid.insert_placeholder")}
        </p>
      ) : null}
      {rowsSelected > 0 ? (
        <p
          role="status"
          className="pointer-events-none absolute bottom-1 left-1 rounded border bg-popover px-1.5 py-0.5 text-xs text-popover-foreground shadow-sm"
        >
          {t("grid.rows_selected", { count: rowsSelected })}
          {notLoaded ? ` · ${t("grid.loaded_rows_only")}` : null}
        </p>
      ) : null}
      {sorting ? <SortButtons columns={source.columns.map((c) => c.name)} sortOf={sortOf} tooltip={sortTooltip} onSort={sortColumn} disabled={sorting.disabledHint !== null} /> : null}
      <DropdownMenu open={menu !== null} onOpenChange={(open) => (open ? undefined : setMenu(null))}>
        <DropdownMenuTrigger asChild>
          <span aria-hidden className="pointer-events-none fixed size-0" style={{ left: menu?.x ?? 0, top: menu?.y ?? 0 }} />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="min-w-52">
          {menu && menuOnSelectedRows ? (
            <>
              <DropdownMenuItem onSelect={() => copySelectedRows()}>{t("grid.copy_rows_tsv", { count: rowsSelected })}</DropdownMenuItem>
              <DropdownMenuItem onSelect={() => copySelectedRows(true)}>{t("grid.copy_rows_header")}</DropdownMenuItem>
              <DropdownMenuItem onSelect={copySelectedAsInsert}>{t("grid.copy_rows_insert", { count: rowsSelected })}</DropdownMenuItem>
              {source.copyParts ? (
                <>
                  <DropdownMenuItem onSelect={() => copyAs("Csv", selectedRows(selection, source.rowCount), null)}>
                    {t("grid.copy_rows_csv", { count: rowsSelected })}
                  </DropdownMenuItem>
                  <DropdownMenuItem onSelect={() => copyAs("Json", selectedRows(selection, source.rowCount), null)}>
                    {t("grid.copy_rows_json", { count: rowsSelected })}
                  </DropdownMenuItem>
                </>
              ) : null}
              {editing ? (
                <>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem className="text-destructive" onSelect={deleteSelected}>
                    {t("grid.delete_rows", { count: rowsSelected })}
                  </DropdownMenuItem>
                </>
              ) : null}
            </>
          ) : menu ? (
            <>
              {menuValue && isPreview(menuValue) ? (
                <DropdownMenuItem onSelect={() => openViewer(menu.col, menu.row, false)}>{t("grid.view_value")}</DropdownMenuItem>
              ) : null}
              <DropdownMenuItem disabled={!menuValue} onSelect={() => menuValue && copy(rowsToTsv([[menuValue]]))}>
                {t("grid.copy_cell")}
              </DropdownMenuItem>
              <DropdownMenuItem disabled={!menuValue} onSelect={() => copy(rowsToTsv(rowsFor([menu.row])))}>
                {t("grid.copy_row_tsv")}
              </DropdownMenuItem>
              <DropdownMenuItem disabled={!menuValue} onSelect={() => copyRowsAsInsert([menu.row])}>
                {t("grid.copy_row_insert")}
              </DropdownMenuItem>
              {source.copyParts && menuValue ? (
                <>
                  <DropdownMenuItem
                    onSelect={() => {
                      const range = menuRange();
                      if (range) copyAs("Csv", range.rows, range.cols);
                    }}
                  >
                    {t("grid.copy_range_csv")}
                  </DropdownMenuItem>
                  <DropdownMenuItem
                    onSelect={() => {
                      const range = menuRange();
                      if (range) copyAs("Json", range.rows, range.cols);
                    }}
                  >
                    {t("grid.copy_range_json")}
                  </DropdownMenuItem>
                </>
              ) : null}
              {editing && menuRef ? (
                <>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem disabled={menuDeleted} onSelect={() => openViewer(menu.col, menu.row, true)}>
                    {t("grid.edit_value")}
                  </DropdownMenuItem>
                  <DropdownMenuItem
                    disabled={menuDeleted}
                    onSelect={() =>
                      editing.dispatch({ type: "edit", row: menuRef, col: menu.col, value: { t: "null" }, original: menuValue })
                    }
                  >
                    {t("grid.set_null")}
                  </DropdownMenuItem>
                  <DropdownMenuItem onSelect={() => editing.dispatch({ type: "revert", row: menuRef, col: menu.col })}>
                    {t("grid.revert_cell")}
                  </DropdownMenuItem>
                  <DropdownMenuItem onSelect={() => editing.dispatch({ type: "revert", row: menuRef })}>
                    {t("grid.revert_row")}
                  </DropdownMenuItem>
                  <DropdownMenuItem
                    disabled={menuDeleted}
                    className="text-destructive"
                    onSelect={() => editing.dispatch({ type: "deleteRow", row: menuRef })}
                  >
                    {t("grid.delete_row")}
                  </DropdownMenuItem>
                </>
              ) : null}
            </>
          ) : null}
        </DropdownMenuContent>
      </DropdownMenu>
      <CellViewer
        target={viewer?.target ?? null}
        onClose={() => setViewer(null)}
        onSave={(value) => {
          if (!viewer || !editing) return;
          editing.dispatch({ type: "edit", row: viewer.row, col: viewer.col, value, original: viewer.original, explicit: true });
        }}
      />
    </div>
  );
}

/**
 * The headers' sort actions for the keyboard: one hidden toolbar (shown
 * while focused) with a button per column, moved through with the arrow
 * keys; Enter / Space sorts like a click, with Shift like Shift+click.
 */
function SortButtons(props: {
  columns: string[];
  sortOf: (col: number) => { desc: boolean; position: number | null } | null;
  tooltip: (col: number) => string;
  onSort: (col: number, multi: boolean) => void;
  disabled: boolean;
}) {
  const { t } = useTranslation();
  const [focused, setFocused] = useState(0);
  const onKeyDown = (e: ReactKeyboardEvent<HTMLButtonElement>, col: number) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      props.onSort(col, e.shiftKey);
    } else if (e.key === "ArrowRight" || e.key === "ArrowLeft") {
      e.preventDefault();
      const next = Math.max(0, Math.min(props.columns.length - 1, col + (e.key === "ArrowRight" ? 1 : -1)));
      setFocused(next);
      (e.currentTarget.parentElement?.children[next] as HTMLElement | undefined)?.focus();
    }
  };
  return (
    <div
      role="toolbar"
      aria-label={t("grid.sort_columns")}
      className="sr-only flex gap-1 focus-within:not-sr-only focus-within:absolute focus-within:top-0 focus-within:left-0 focus-within:z-10 focus-within:max-w-full focus-within:overflow-x-auto focus-within:rounded focus-within:border focus-within:bg-popover focus-within:p-1 focus-within:text-xs"
    >
      {props.columns.map((name, col) => {
        const sort = props.sortOf(col);
        const state = sort
          ? `${sort.desc ? t("grid.sort_state_desc") : t("grid.sort_state_asc")}${sort.position ? ` (${sort.position})` : ""}`
          : null;
        return (
          <button
            key={col}
            type="button"
            tabIndex={col === focused ? 0 : -1}
            aria-disabled={props.disabled || undefined}
            aria-label={state ? t("grid.sort_by_state", { column: name, state }) : t("grid.sort_by", { column: name })}
            title={props.tooltip(col)}
            className="shrink-0 rounded px-1.5 py-0.5 hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
            onFocus={() => setFocused(col)}
            onKeyDown={(e) => onKeyDown(e, col)}
            onClick={(e) => props.onSort(col, e.shiftKey)}
          >
            {name}
            {sort ? (sort.desc ? " ↓" : " ↑") : ""}
            {sort?.position ? sort.position : ""}
          </button>
        );
      })}
    </div>
  );
}
