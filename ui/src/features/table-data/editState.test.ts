import { describe, expect, it } from "vitest";
import type { CellInput, IpcValue } from "@/ipc/bindings";
import { EMPTY_EDITS, type EditAction, editReducer, pendingCount, type PendingEdits, rowKeyValues, toRowEdits } from "./editState";

const original: IpcValue[][] = [
  [{ t: "int", v: 1 }, { t: "text", v: "An" }, { t: "null" }],
  [{ t: "int", v: 2 }, { t: "text", v: "Bình" }, { t: "text", v: "b@x" }],
  [{ t: "int", v: 3 }, { t: "text", v: "Chi" }, { t: "null" }],
];
const SOURCES = ["id", "name", "email"];
const keyOf = (i: number) => rowKeyValues(["id"], SOURCES, original[i]) ?? undefined;

function run(...actions: EditAction[]): PendingEdits {
  return actions.reduce(editReducer, EMPTY_EDITS);
}

const existing = (index: number) => ({ kind: "existing", index }) as const;
const added = (index: number) => ({ kind: "new", index }) as const;
/** An edit of an existing row, as the grid sends it (original value and key of that moment). */
type Edit = Extract<EditAction, { type: "edit" }>;
const edit = (i: number, col: number, value: CellInput, explicit = false): Edit => ({
  type: "edit",
  row: existing(i),
  col,
  value,
  original: original[i]![col],
  key: keyOf(i),
  explicit,
});

describe("editState", () => {
  it("editState_edit_revert_insert_delete", () => {
    let s = run(edit(0, 1, { t: "text", v: "Bé Na" }), edit(0, 2, { t: "text", v: "a@x" }));
    expect(s.updates.get(0)?.cells.size).toBe(2);
    expect(pendingCount(s)).toBe(1);

    // Typing the original value back drops that change.
    s = editReducer(s, edit(0, 1, { t: "text", v: "An" }));
    expect([...s.updates.get(0)!.cells.keys()]).toEqual([2]);
    // NULL over NULL is no change either.
    s = editReducer(s, edit(2, 2, { t: "null" }));
    expect(s.updates.has(2)).toBe(false);

    // Revert one cell, then the row is clean.
    s = editReducer(s, { type: "revert", row: existing(0), col: 2 });
    expect(s.updates.size).toBe(0);
    expect(pendingCount(s)).toBe(0);

    // Insert rows and fill them; deleting a new row just drops it.
    s = editReducer(s, { type: "insertRow" });
    s = editReducer(s, { type: "insertRow" });
    s = editReducer(s, { type: "edit", row: added(1), col: 1, value: { t: "text", v: "Dũng" } });
    expect(s.inserts).toHaveLength(2);
    s = editReducer(s, { type: "deleteRow", row: added(0) });
    expect(s.inserts).toHaveLength(1);
    expect(s.inserts[0]!.get(1)).toEqual({ t: "text", v: "Dũng" });

    // Deleting an edited row drops its edits; edits to a deleted row are ignored; revert undeletes.
    s = editReducer(s, edit(1, 1, { t: "text", v: "x" }));
    s = editReducer(s, { type: "deleteRow", row: existing(1), key: keyOf(1) });
    expect(s.deletes.get(1)).toEqual([{ column: "id", value: { t: "int", v: 2 } }]);
    expect(s.updates.has(1)).toBe(false);
    s = editReducer(s, edit(1, 1, { t: "text", v: "y" }));
    expect(s.updates.has(1)).toBe(false);
    expect(pendingCount(s)).toBe(2);
    const reverted = editReducer(s, { type: "revert", row: existing(1) });
    expect(reverted.deletes.size).toBe(0);

    // A change of an existing row without its key cannot be recorded.
    expect(editReducer(EMPTY_EDITS, { ...edit(0, 1, { t: "text", v: "z" }), key: undefined })).toBe(EMPTY_EDITS);

    // The previous state is never mutated.
    expect(s.deletes.has(1)).toBe(true);
    expect(editReducer(s, { type: "clear" })).toEqual(EMPTY_EDITS);
  });

  it("toRowEdits_uses_original_key_values", () => {
    let s = run(
      // The key column itself changes: the WHERE must still use the old key.
      edit(1, 0, { t: "text", v: "20" }),
      edit(1, 2, { t: "null" }),
      { type: "deleteRow", row: existing(2), key: keyOf(2) },
      { type: "insertRow" },
      { type: "edit", row: added(0), col: 1, value: { t: "text", v: "Dũng" } },
    );
    // The data was reloaded and row 1 is now another row: a later change
    // still names the row by the key captured at its first change.
    s = editReducer(s, {
      ...edit(1, 1, { t: "text", v: "Bé" }),
      key: [{ column: "id", value: { t: "int", v: 99 } }],
    });
    expect(toRowEdits(s, SOURCES)).toEqual([
      { kind: "delete", key: [{ column: "id", value: { t: "int", v: 3 } }] },
      {
        kind: "update",
        key: [{ column: "id", value: { t: "int", v: 2 } }],
        changes: [
          { column: "id", value: { t: "text", v: "20" } },
          { column: "email", value: { t: "null" } },
          { column: "name", value: { t: "text", v: "Bé" } },
        ],
      },
      { kind: "insert", values: [{ column: "name", value: { t: "text", v: "Dũng" } }] },
    ]);
    // A changed column without a source column cannot be written.
    expect(() => toRowEdits(s, ["id", "name", null])).toThrow();
    // Keys are found by source column, never by display name.
    expect(rowKeyValues(["id"], ["user_id", "name"], original[0])).toBeNull();
  });

  it("ignores text typed or pasted over binary values, and Delete-key clears of non-text cells", () => {
    const row: IpcValue[] = [
      { t: "int", v: 1 },
      { t: "bytes", v: { hex: "dead" } },
      { t: "bytes_preview", v: { hex: "00", len: 5000 } },
      { t: "text", v: "note" },
      { t: "date", v: "2026-12-13" },
    ];
    const key = [{ column: "id", value: row[0]! }];
    const typed = (col: number, v: string, explicit = false): Edit => ({
      type: "edit",
      row: existing(0),
      col,
      value: { t: "text", v },
      original: row[col],
      key,
      explicit,
    });
    // "0xbeef" would be stored as six ASCII bytes: never a change.
    expect(run(typed(1, "0xbeef"), typed(2, "0xbeef"), typed(1, "x", true))).toEqual(EMPTY_EDITS);
    // A binary value can still be set to NULL.
    expect(run({ ...typed(1, ""), value: { t: "null" } }).updates.get(0)?.cells.get(1)).toEqual({ t: "null" });
    // Delete key: '' over a number or a date is no change; over text it is ''.
    expect(run(typed(0, ""), typed(4, ""))).toEqual(EMPTY_EDITS);
    expect(run(typed(3, "")).updates.get(0)?.cells.get(3)).toEqual({ t: "text", v: "" });
    // Clearing a typed number back to empty drops the change.
    expect(run(typed(0, "7"), typed(0, "")).updates.size).toBe(0);
    // Chosen in the viewer, an empty text is meant.
    expect(run(typed(4, "", true)).updates.get(0)?.cells.get(4)).toEqual({ t: "text", v: "" });
  });
});
