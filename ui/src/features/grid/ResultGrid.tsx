import "@glideapps/glide-data-grid/dist/index.css";
import {
  CompactSelection,
  type DataEditorProps,
  DataEditor,
  type GridSelection,
  type DrawCellCallback,
  type GridCell,
  GridCellKind,
  type GridColumn,
  type Item,
  type Theme,
} from "@glideapps/glide-data-grid";
import { useCallback, useMemo, useState, useSyncExternalStore } from "react";
import { useTranslation } from "react-i18next";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import type { CellInput, ColumnMeta_Serialize, DataSourceKind, IpcFullValue, IpcValue } from "@/ipc/bindings";
import type { EditAction, PendingEdits, RowRef } from "@/features/table-data/editState";
import { handleShortcuts, isTextTarget } from "@/lib/shortcuts";
import { CellViewer, type ViewerTarget } from "./CellViewer";
import { temporalKind } from "./temporal";
import { isPreview, NULL_TEXT_COLOR, opensInViewer, rowsToInsert, rowsToTsv, toGridCell } from "./cellContent";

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
  light: { edited: "#fef9c3", inserted: "#dcfce7", deleted: "#9ca3af" },
  dark: { edited: "#422006", inserted: "#052e16", deleted: "#6b7280" },
};

const DARK_THEME: Partial<Theme> = {
  bgCell: "#0a0a0a",
  bgCellMedium: "#171717",
  bgHeader: "#171717",
  bgHeaderHasFocus: "#262626",
  bgHeaderHovered: "#262626",
  bgBubble: "#262626",
  bgBubbleSelected: "#404040",
  bgSearchResult: "#423c24",
  borderColor: "rgba(255, 255, 255, 0.12)",
  drilldownBorder: "rgba(255, 255, 255, 0.2)",
  textDark: "#e5e5e5",
  textMedium: "#a3a3a3",
  textLight: "#737373",
  textBubble: "#e5e5e5",
  textHeader: "#d4d4d4",
  textHeaderSelected: "#0a0a0a",
  bgIconHeader: "#a3a3a3",
  fgIconHeader: "#0a0a0a",
  linkColor: "#60a5fa",
};

function subscribeDark(onChange: () => void) {
  const observer = new MutationObserver(onChange);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
  return () => observer.disconnect();
}

/** Follows the app theme (`dark` class on `<html>`). */
function useDark(): boolean {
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
 * of a preview (also on double-click / Enter). The selected rows can be
 * copied as `INSERT` and (when editing) marked deleted with shortcuts
 * (`SHORTCUTS`).
 *
 * With `editing`, cells are edited in place (pending changes have a light
 * yellow background), rows can be added (green) or deleted (struck through)
 * and changes reverted; nothing is sent until the owner applies them.
 */
export function ResultGrid({
  source,
  kind,
  tableName,
  editing,
  label,
}: {
  source: GridSource;
  kind: DataSourceKind;
  /** Quoted table name for "copy as INSERT". */
  tableName: string;
  editing: GridEditing | null;
  label: string;
}) {
  const { t } = useTranslation();
  const dark = useDark();
  const colors = dark ? COLORS.dark : COLORS.light;
  const [menu, setMenu] = useState<Menu | null>(null);
  const [viewer, setViewer] = useState<{ target: ViewerTarget; row: RowRef; col: number; original?: IpcValue } | null>(null);
  const [widths, setWidths] = useState<Record<number, number>>({});
  const [selection, setSelection] = useState<GridSelection>(NO_SELECTION);
  const edits = editing?.state;
  const inserted = edits?.inserts.length ?? 0;
  const total = source.rowCount + inserted;
  const lengthLabel = useCallback((n: number) => t("grid.length", { count: n }), [t]);
  const defaultLabel = t("grid.default");

  const columns: GridColumn[] = useMemo(
    () =>
      source.columns.map((c, i) => ({
        id: String(i),
        title: c.name,
        width: widths[i] ?? Math.min(320, Math.max(80, c.name.length * 9 + 32)),
      })),
    [source.columns, widths],
  );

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
      const cell = cellContent(item);
      // No in-place text editor for date / time cells: activating one opens the picker.
      return temporalOf(item[0]) && cell.kind === GridCellKind.Text ? { ...cell, allowOverlay: false, cursor: "pointer" } : cell;
    },
    [cellContent, temporalOf],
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
  /** ⌘/Ctrl+Shift+C: the selected rows of the result as INSERT statements (clipboard only). */
  const copySelectedAsInsert = () => {
    const rows = rowsFor(selectedRows(selection, source.rowCount));
    if (rows.length > 0) copy(rowsToInsert(tableName, source.columns.map((c) => c.name), rows, kind));
  };

  return (
    <div
      className="relative h-full"
      aria-label={label}
      role="region"
      onKeyDownCapture={(e) => {
        if (isTextTarget(e.target)) return;
        handleShortcuts(e, {
          "grid.delete_rows": editing ? deleteSelected : undefined,
          "grid.copy_insert": copySelectedAsInsert,
        });
      }}
    >
      <DataEditor
        gridSelection={selection}
        onGridSelectionChange={setSelection}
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
          setMenu({ x: event.bounds.x + event.localEventX, y: event.bounds.y + event.localEventY, col, row });
        }}
        onVisibleRegionChanged={(range) => source.requestRows(range.y, range.y + range.height)}
        onColumnResize={(_column, width, index) => setWidths((w) => ({ ...w, [index]: width }))}
        drawCell={drawCell}
        rowMarkers="number"
        smoothScrollX
        smoothScrollY
        width="100%"
        height="100%"
        theme={dark ? DARK_THEME : undefined}
      />
      <DropdownMenu open={menu !== null} onOpenChange={(open) => (open ? undefined : setMenu(null))}>
        <DropdownMenuTrigger asChild>
          <span aria-hidden className="pointer-events-none fixed size-0" style={{ left: menu?.x ?? 0, top: menu?.y ?? 0 }} />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="min-w-52">
          {menu ? (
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
              <DropdownMenuItem
                disabled={!menuValue}
                onSelect={() => copy(rowsToInsert(tableName, source.columns.map((c) => c.name), rowsFor([menu.row]), kind))}
              >
                {t("grid.copy_row_insert")}
              </DropdownMenuItem>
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
