import { editText, isPreview } from "@/features/grid/cellContent";
import type { CellInput, IpcValue, RowEditInput } from "@/ipc/bindings";

/** A row of the grid's data, by position: rows of the result, or rows added in the grid. */
export type RowRef = { kind: "existing"; index: number } | { kind: "new"; index: number };

/** Position of a row of the result (stable while the same data is shown). */
export type RowKey = number;

/** Values typed into an added row, by column index. */
export type NewRow = Map<number, CellInput>;

/**
 * Changes waiting to be applied. Columns are indexes into the result's
 * columns; values are what the user typed (the server casts them).
 */
export interface PendingEdits {
  updates: Map<RowKey, Map<number, CellInput>>;
  inserts: NewRow[];
  deletes: Set<RowKey>;
}

export const EMPTY_EDITS: PendingEdits = { updates: new Map(), inserts: [], deletes: new Set() };

export type EditAction =
  /** Sets a cell. `original` (existing rows) lets typing the old value back drop the change. */
  | { type: "edit"; row: RowRef; col: number; value: CellInput; original?: IpcValue }
  | { type: "insertRow" }
  | { type: "deleteRow"; row: RowRef }
  /** Reverts one cell, or the whole row (edits and deletion) without `col`. */
  | { type: "revert"; row: RowRef; col?: number }
  | { type: "clear" };

/** Whether `input` is what the cell already holds. */
function unchanged(original: IpcValue | undefined, input: CellInput): boolean {
  if (!original) return false;
  if (original.t === "null") return input.t === "null";
  if (input.t === "null" || isPreview(original)) return false;
  return editText(original) === input.v;
}

function withoutCell(updates: PendingEdits["updates"], row: RowKey, col: number) {
  const next = new Map(updates);
  const cells = new Map(next.get(row));
  cells.delete(col);
  if (cells.size === 0) next.delete(row);
  else next.set(row, cells);
  return next;
}

/** Pure reducer over [`PendingEdits`]; never mutates its input. */
export function editReducer(state: PendingEdits, action: EditAction): PendingEdits {
  switch (action.type) {
    case "clear":
      return EMPTY_EDITS;
    case "insertRow":
      return { ...state, inserts: [...state.inserts, new Map()] };
    case "edit": {
      const { row, col, value } = action;
      if (row.kind === "new") {
        if (!state.inserts[row.index]) return state;
        const inserts = state.inserts.slice();
        inserts[row.index] = new Map(inserts[row.index]).set(col, value);
        return { ...state, inserts };
      }
      if (state.deletes.has(row.index)) return state;
      if (unchanged(action.original, value)) {
        return state.updates.get(row.index)?.has(col) ? { ...state, updates: withoutCell(state.updates, row.index, col) } : state;
      }
      const updates = new Map(state.updates);
      updates.set(row.index, new Map(updates.get(row.index)).set(col, value));
      return { ...state, updates };
    }
    case "deleteRow": {
      const { row } = action;
      if (row.kind === "new") return { ...state, inserts: state.inserts.filter((_, i) => i !== row.index) };
      const updates = new Map(state.updates);
      updates.delete(row.index);
      return { ...state, updates, deletes: new Set(state.deletes).add(row.index) };
    }
    case "revert": {
      const { row, col } = action;
      if (row.kind === "new") {
        if (col === undefined) return { ...state, inserts: state.inserts.filter((_, i) => i !== row.index) };
        if (!state.inserts[row.index]) return state;
        const inserts = state.inserts.slice();
        const cells = new Map(inserts[row.index]);
        cells.delete(col);
        inserts[row.index] = cells;
        return { ...state, inserts };
      }
      if (col !== undefined) return { ...state, updates: withoutCell(state.updates, row.index, col) };
      const updates = new Map(state.updates);
      updates.delete(row.index);
      const deletes = new Set(state.deletes);
      deletes.delete(row.index);
      return { ...state, updates, deletes };
    }
  }
}

/** Rows with a pending change (edited, added or deleted). */
export function pendingCount(state: PendingEdits): number {
  return state.updates.size + state.inserts.length + state.deletes.size;
}

export interface RowEditContext {
  /** The table's key columns (source names). */
  keyColumns: string[];
  /** Each result column's name in the table (`null`: not a table column). */
  sourceColumns: (string | null)[];
  /** The row as the grid received it (key values are sent back unchanged). */
  original: (index: RowKey) => IpcValue[] | undefined;
}

function sourceName(ctx: RowEditContext, col: number): string {
  const name = ctx.sourceColumns[col];
  if (!name) throw new Error(`column ${col} is not a table column`);
  return name;
}

/**
 * The edits to send: deletes, then updates, then inserts. A row is named by
 * the ORIGINAL values of its key columns as fetched, so changing a key
 * column still updates the right row.
 */
export function toRowEdits(state: PendingEdits, ctx: RowEditContext): RowEditInput[] {
  const key = (index: RowKey) => {
    const row = ctx.original(index);
    if (!row) throw new Error(`row ${index} is not loaded`);
    return ctx.keyColumns.map((column) => {
      const col = ctx.sourceColumns.indexOf(column);
      if (col < 0 || row[col] === undefined) throw new Error(`key column ${column} is not in the result`);
      return { column, value: row[col] };
    });
  };
  const cells = (map: Map<number, CellInput>) => [...map].map(([col, value]) => ({ column: sourceName(ctx, col), value }));
  const sorted = <T>(m: Map<RowKey, T> | Set<RowKey>) => [...m.keys()].sort((a, b) => a - b);
  return [
    ...sorted(state.deletes).map((i): RowEditInput => ({ kind: "delete", key: key(i) })),
    ...sorted(state.updates).map((i): RowEditInput => ({ kind: "update", key: key(i), changes: cells(state.updates.get(i)!) })),
    ...state.inserts.map((row): RowEditInput => ({ kind: "insert", values: cells(row) })),
  ];
}
