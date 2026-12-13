import { CompactSelection, type DataEditorProps, GridCellKind } from "@glideapps/glide-data-grid";

/** Rows the stand-in draws (enough for the tests' small results). */
const MAX_ROWS = 50;

/**
 * jsdom has no canvas, so Glide Data Grid cannot draw there. Tests use this
 * stand-in: a plain table built from the same `columns` / `getCellContent`,
 * so what the grid would show (and how cells are built) is still checked.
 * Double-clicking a cell activates it, right-clicking opens its context menu.
 * Clicking a header calls `onHeaderClicked` (with the modifier keys).
 * Clicking a cell selects it; ⌘/Ctrl-clicking adds its whole row to the
 * selected rows (like the row markers).
 */
export function MockDataEditor(props: DataEditorProps) {
  const rows = Math.min(props.rows, MAX_ROWS);
  return (
    <table aria-label="data grid">
      <thead>
        <tr>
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
          <tr key={row}>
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
                  onClick={(e) => {
                    const current = props.gridSelection;
                    const rowsSel = current?.rows ?? CompactSelection.empty();
                    props.onGridSelectionChange?.(
                      e.metaKey || e.ctrlKey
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
}
