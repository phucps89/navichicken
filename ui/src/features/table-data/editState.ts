import { editText, isPreview } from "@/features/grid/cellContent";
import type { CellInput, IpcValue, KeyValueInput, RowEditInput } from "@/ipc/bindings";

/** A row of the grid's data, by position: rows of the result, or rows added in the grid. */
export type RowRef = { kind: "existing"; index: number } | { kind: "new"; index: number };

/** Position of a row of the result (stable while the same data is shown). */
export type RowKey = number;

/** Values typed into an added row, by column index. */
export type NewRow = Map<number, CellInput>;

/** Changes to one existing row, and the key that names it (captured at the first change). */
export interface RowUpdate {
  key: KeyValueInput[];
  cells: Map<number, CellInput>;
}

/**
 * Changes waiting to be applied. Columns are indexes into the result's
 * columns; values are what the user typed (the server casts them). Each
 * changed or deleted row keeps the ORIGINAL values of its key columns as
 * they were when it was first changed, so reloading the data can never
 * point a change at another row.
 */
export interface PendingEdits {
  updates: Map<RowKey, RowUpdate>;
  inserts: NewRow[];
  deletes: Map<RowKey, KeyValueInput[]>;
}

export const EMPTY_EDITS: PendingEdits = { updates: new Map(), inserts: [], deletes: new Map() };

export type EditAction =
  /**
   * Sets a cell. For existing rows, `original` lets typing the old value
   * back drop the change and `key` names the row. `explicit`: chosen in the
   * value viewer (an empty text is then meant, see [`editReducer`]).
   */
  | { type: "edit"; row: RowRef; col: number; value: CellInput; original?: IpcValue; key?: KeyValueInput[]; explicit?: boolean }
  | { type: "insertRow" }
  | { type: "deleteRow"; row: RowRef; key?: KeyValueInput[] }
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

/**
 * Typed text that must not become a change of this cell:
 * - binary values: text would be stored as its characters' bytes, so they
 *   are only set to NULL (pastes and editors are ignored);
 * - an empty text over anything but text (the Delete key clearing a
 *   number, a date, NULL..) is no change; text columns keep `''`.
 */
function refused(original: IpcValue | undefined, input: CellInput, explicit: boolean): boolean {
  if (!original || input.t !== "text") return false;
  if (original.t === "bytes" || original.t === "bytes_preview") return true;
  return input.v === "" && !explicit && original.t !== "text";
}

function withoutCell(updates: PendingEdits["updates"], row: RowKey, col: number) {
  const next = new Map(updates);
  const update = next.get(row);
  if (!update) return next;
  const cells = new Map(update.cells);
  cells.delete(col);
  if (cells.size === 0) next.delete(row);
  else next.set(row, { key: update.key, cells });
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
      if (state.deletes.has(row.index) || refused(action.original, value, action.explicit === true)) {
        // Clearing a typed change back to empty over NULL or a non-text
        // value means "no change" (binary values are simply ignored).
        const clearing = value.t === "text" && value.v === "" && action.original?.t !== "bytes";
        return clearing && state.updates.get(row.index)?.cells.has(col)
          ? { ...state, updates: withoutCell(state.updates, row.index, col) }
          : state;
      }
      if (unchanged(action.original, value)) {
        return state.updates.get(row.index)?.cells.has(col) ? { ...state, updates: withoutCell(state.updates, row.index, col) } : state;
      }
      const current = state.updates.get(row.index);
      // The row's key is captured once, at its first change.
      const key = current?.key ?? action.key;
      if (!key) return state;
      const updates = new Map(state.updates);
      updates.set(row.index, { key, cells: new Map(current?.cells).set(col, value) });
      return { ...state, updates };
    }
    case "deleteRow": {
      const { row } = action;
      if (row.kind === "new") return { ...state, inserts: state.inserts.filter((_, i) => i !== row.index) };
      const key = state.updates.get(row.index)?.key ?? action.key;
      if (!key) return state;
      const updates = new Map(state.updates);
      updates.delete(row.index);
      return { ...state, updates, deletes: new Map(state.deletes).set(row.index, key) };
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
      const deletes = new Map(state.deletes);
      deletes.delete(row.index);
      return { ...state, updates, deletes };
    }
  }
}

/** Rows with a pending change (edited, added or deleted). */
export function pendingCount(state: PendingEdits): number {
  return state.updates.size + state.inserts.length + state.deletes.size;
}

/**
 * The key of a row as the grid received it: the original values of the
 * key columns (found by source column name, never by display name).
 * `null` when the row is not loaded or a key column is not in the result.
 */
export function rowKeyValues(keyColumns: string[], sourceColumns: (string | null)[], row: IpcValue[] | undefined): KeyValueInput[] | null {
  if (!row || keyColumns.length === 0) return null;
  const key: KeyValueInput[] = [];
  for (const column of keyColumns) {
    const value = row[sourceColumns.indexOf(column)];
    if (value === undefined) return null;
    key.push({ column, value });
  }
  return key;
}

/**
 * The edits to send: deletes, then updates, then inserts, each existing
 * row named by the key captured when it was first changed.
 */
export function toRowEdits(state: PendingEdits, sourceColumns: (string | null)[]): RowEditInput[] {
  const sourceName = (col: number) => {
    const name = sourceColumns[col];
    if (!name) throw new Error(`column ${col} is not a table column`);
    return name;
  };
  const cells = (map: Map<number, CellInput>) => [...map].map(([col, value]) => ({ column: sourceName(col), value }));
  const sorted = <T>(m: Map<RowKey, T>) => [...m.entries()].sort(([a], [b]) => a - b);
  return [
    ...sorted(state.deletes).map(([, key]): RowEditInput => ({ kind: "delete", key })),
    ...sorted(state.updates).map(([, u]): RowEditInput => ({ kind: "update", key: u.key, changes: cells(u.cells) })),
    ...state.inserts.map((row): RowEditInput => ({ kind: "insert", values: cells(row) })),
  ];
}
