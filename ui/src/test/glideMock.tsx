import {
  CompactSelection,
  type DataEditorProps,
  type DataEditorRef,
  type GridSelection,
  GridCellKind,
} from "@glideapps/glide-data-grid";
import { forwardRef, useImperativeHandle, useRef } from "react";
import { scrolledTo } from "./gridCalls";

/** Rows the stand-in draws (enough for the tests' small results). */
const MAX_ROWS = 50;

/**
 * jsdom has no canvas, so Glide Data Grid cannot draw there. Tests use this
 * stand-in: a plain table built from the same `columns` / `getCellContent`,
 * so what the grid would show (and how cells are built) is still checked.
 * Double-clicking a cell activates it, right-clicking opens its context menu.
 * Clicking a header calls `onHeaderClicked` (with the modifier keys).
 * With row markers, each row starts with its number (a row header): clicking
 * it selects the row as Glide does (⌘/Ctrl toggles, Shift extends from the
 * last clicked row), moving over it with the button down reports
 * `onMouseMove`, right-clicking opens the context menu at column -1; the
 * corner selects (or clears) all rows; Escape clears the selection.
 * Clicking a cell selects it, Shift+clicking another extends the range; ⌘/Ctrl-clicking adds its whole row to the
 * selected rows (like the row markers).
 * A cell's background override is its `data-bg`; the ref's `scrollTo`
 * calls are recorded in `scrolledTo` (`gridCalls`), `focus` focuses the table.
 */
export const MockDataEditor = forwardRef<DataEditorRef, DataEditorProps>(function MockDataEditor(props, ref) {
  const table = useRef<HTMLTableElement>(null);
  useImperativeHandle(
    ref,
    () =>
      ({
        scrollTo: (col: unknown, row: unknown) => {
          if (typeof col === "number" && typeof row === "number") scrolledTo.push([col, row]);
        },
        focus: () => table.current?.focus(),
      }) as unknown as DataEditorRef,
  );
  const rows = Math.min(props.rows, MAX_ROWS);
  const markers = props.rowMarkers !== undefined && props.rowMarkers !== "none";
  const last = useRef<number | undefined>(undefined);
  const selected = props.gridSelection?.rows ?? CompactSelection.empty();
  const selectRows = (next: CompactSelection) =>
    props.onGridSelectionChange?.({ columns: CompactSelection.empty(), rows: next, current: undefined } satisfies GridSelection);
  const clickMarker = (row: number, e: { metaKey: boolean; ctrlKey: boolean; shiftKey: boolean }) => {
    if (e.shiftKey && last.current !== undefined && selected.hasIndex(last.current)) {
      selectRows(CompactSelection.fromSingleSelection([Math.min(last.current, row), Math.max(last.current, row) + 1]));
    } else if (e.metaKey || e.ctrlKey) {
      if (selected.hasIndex(row)) selectRows(selected.remove(row));
      else {
        selectRows(selected.add(row));
        last.current = row;
      }
    } else if (selected.hasIndex(row) && selected.length === 1) {
      selectRows(CompactSelection.empty());
    } else {
      selectRows(CompactSelection.fromSingleSelection(row));
      last.current = row;
    }
  };
  return (
    <table
      ref={table}
      tabIndex={0}
      aria-label="data grid"
      onKeyDown={(e) => {
        if (e.key === "Escape") selectRows(CompactSelection.empty());
      }}
    >
      <thead>
        <tr>
          {markers ? (
            <th
              scope="col"
              aria-label="select all rows"
              onClick={() =>
                selectRows(selected.length !== props.rows ? CompactSelection.fromSingleSelection([0, props.rows]) : CompactSelection.empty())
              }
            />
          ) : null}
          {props.columns.map((c, i) => (
            <th
              key={i}
              scope="col"
              onClick={(e) =>
                props.onHeaderClicked?.(i, {
                  shiftKey: e.shiftKey,
                  ctrlKey: e.ctrlKey,
                  metaKey: e.metaKey,
                  preventDefault: () => undefined,
                } as never)
              }
            >
              {c.title}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {Array.from({ length: rows }, (_, row) => (
          <tr key={row} aria-selected={selected.hasIndex(row)}>
            {markers ? (
              <th
                scope="row"
                onClick={(e) => clickMarker(row, e)}
                onMouseMove={(e) => props.onMouseMove?.({ kind: "cell", location: [-1, row], buttons: e.buttons } as never)}
                onContextMenu={(e) => {
                  e.preventDefault();
                  props.onCellContextMenu?.([-1, row], {
                    bounds: { x: 0, y: 0, width: 0, height: 0 },
                    localEventX: 0,
                    localEventY: 0,
                    preventDefault: () => undefined,
                  } as never);
                }}
              >
                {row + 1}
              </th>
            ) : null}
            {props.columns.map((_, col) => {
              const cell = props.getCellContent([col, row]);
              const text =
                cell.kind === GridCellKind.Text
                  ? cell.displayData
                  : cell.kind === GridCellKind.Boolean
                    ? String(cell.data)
                    : cell.kind === GridCellKind.Loading
                      ? "…"
                      : "";
              return (
                <td
                  key={col}
                  data-bg={cell.themeOverride?.bgCell}
                  onClick={(e) => {
                    const current = props.gridSelection;
                    const rowsSel = current?.rows ?? CompactSelection.empty();
                    const from = current?.current?.cell;
                    props.onGridSelectionChange?.(
                      e.shiftKey && from
                        ? {
                            columns: CompactSelection.empty(),
                            rows: CompactSelection.empty(),
                            current: {
                              cell: from,
                              range: {
                                x: Math.min(from[0], col),
                                y: Math.min(from[1], row),
                                width: Math.abs(from[0] - col) + 1,
                                height: Math.abs(from[1] - row) + 1,
                              },
                              rangeStack: [],
                            },
                          }
                        : e.metaKey || e.ctrlKey
                        ? { columns: CompactSelection.empty(), rows: rowsSel.add(row), current: undefined }
                        : {
                            columns: CompactSelection.empty(),
                            rows: CompactSelection.empty(),
                            current: { cell: [col, row], range: { x: col, y: row, width: 1, height: 1 }, rangeStack: [] },
                          },
                    );
                  }}
                  onDoubleClick={() => props.onCellActivated?.([col, row])}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    props.onCellContextMenu?.([col, row], {
                      bounds: { x: 0, y: 0, width: 0, height: 0 },
                      localEventX: 0,
                      localEventY: 0,
                      preventDefault: () => undefined,
                    } as never);
                  }}
                >
                  {text}
                </td>
              );
            })}
          </tr>
        ))}
      </tbody>
    </table>
  );
});
