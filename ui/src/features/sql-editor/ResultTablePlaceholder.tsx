import { useState } from "react";
import type { IpcValue } from "@/ipc/bindings";
import type { RowsView } from "./runModel";

const ROW_HEIGHT = 24;
/** Rows drawn beyond the visible ones, and the minimum drawn when the height is unknown. */
const OVERSCAN = 20;
const MIN_ROWS = 50;

/** A cell as text (the data grid will show values properly). */
export function formatValue(v: IpcValue): string {
  switch (v.t) {
    case "null":
      return "NULL";
    case "bool":
      return String(v.v);
    case "int":
    case "float":
      return String(v.v);
    case "text_preview":
      return `${v.v.preview}…`;
    case "bytes":
      return `0x${v.v.hex}`;
    case "bytes_preview":
      return `0x${v.v.hex}…`;
    case "array":
      return `[${v.v.map(formatValue).join(", ")}]`;
    case "other":
      return v.v.text;
    default:
      return v.v;
  }
}

/**
 * The first page of a result set as a plain windowed table. A stand-in until
 * the data grid (Glide Data Grid, with paging and editing) replaces it.
 */
export function ResultTablePlaceholder({ view, label }: { view: RowsView; label: string }) {
  const [scrollTop, setScrollTop] = useState(0);
  const [height, setHeight] = useState(0);
  const rows = view.first_page;
  const first = Math.max(0, Math.floor(scrollTop / ROW_HEIGHT) - OVERSCAN);
  const count = Math.max(MIN_ROWS, Math.ceil(height / ROW_HEIGHT) + 2 * OVERSCAN);
  const last = Math.min(rows.length, first + count);

  return (
    <div
      className="h-full overflow-auto"
      onScroll={(e) => {
        setScrollTop(e.currentTarget.scrollTop);
        setHeight(e.currentTarget.clientHeight);
      }}
      ref={(el) => {
        if (el && el.clientHeight !== height) setHeight(el.clientHeight);
      }}
    >
      <table aria-label={label} className="w-max min-w-full border-collapse font-mono text-xs">
        <thead className="sticky top-0 bg-muted">
          <tr>
            {view.columns.map((c, i) => (
              <th key={i} scope="col" title={c.db_type} className="border-r border-b px-2 py-1 text-left font-semibold">
                {c.name}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {first > 0 ? <tr aria-hidden style={{ height: first * ROW_HEIGHT }} /> : null}
          {rows.slice(first, last).map((row, i) => (
            <tr key={first + i} style={{ height: ROW_HEIGHT }} className="even:bg-muted/40">
              {row.map((cell, j) => (
                <td
                  key={j}
                  className={
                    cell.t === "null"
                      ? "max-w-96 truncate border-r px-2 text-muted-foreground italic"
                      : "max-w-96 truncate border-r px-2"
                  }
                >
                  {formatValue(cell)}
                </td>
              ))}
            </tr>
          ))}
          {last < rows.length ? <tr aria-hidden style={{ height: (rows.length - last) * ROW_HEIGHT }} /> : null}
        </tbody>
      </table>
    </div>
  );
}
