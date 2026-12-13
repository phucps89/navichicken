import { describe, expect, it } from "vitest";
import type { IpcValue } from "@/ipc/bindings";
import { EMPTY_EDITS, type EditAction, editReducer, pendingCount, type PendingEdits, toRowEdits } from "./editState";

const original: IpcValue[][] = [
  [{ t: "int", v: 1 }, { t: "text", v: "An" }, { t: "null" }],
  [{ t: "int", v: 2 }, { t: "text", v: "Bình" }, { t: "text", v: "b@x" }],
  [{ t: "int", v: 3 }, { t: "text", v: "Chi" }, { t: "null" }],
];

function run(...actions: EditAction[]): PendingEdits {
  return actions.reduce(editReducer, EMPTY_EDITS);
}

const existing = (index: number) => ({ kind: "existing", index }) as const;
const added = (index: number) => ({ kind: "new", index }) as const;

describe("editState", () => {
  it("editState_edit_revert_insert_delete", () => {
    let s = run(
      { type: "edit", row: existing(0), col: 1, value: { t: "text", v: "Bé Na" }, original: original[0]![1] },
      { type: "edit", row: existing(0), col: 2, value: { t: "text", v: "a@x" }, original: original[0]![2] },
    );
    expect(s.updates.get(0)?.size).toBe(2);
    expect(pendingCount(s)).toBe(1);

    // Typing the original value back drops that change.
    s = editReducer(s, { type: "edit", row: existing(0), col: 1, value: { t: "text", v: "An" }, original: original[0]![1] });
    expect([...s.updates.get(0)!.keys()]).toEqual([2]);
    // NULL over NULL is no change either.
    s = editReducer(s, { type: "edit", row: existing(2), col: 2, value: { t: "null" }, original: original[2]![2] });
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
    s = editReducer(s, { type: "edit", row: existing(1), col: 1, value: { t: "text", v: "x" }, original: original[1]![1] });
    s = editReducer(s, { type: "deleteRow", row: existing(1) });
    expect(s.deletes.has(1)).toBe(true);
    expect(s.updates.has(1)).toBe(false);
    s = editReducer(s, { type: "edit", row: existing(1), col: 1, value: { t: "text", v: "y" }, original: original[1]![1] });
    expect(s.updates.has(1)).toBe(false);
    expect(pendingCount(s)).toBe(2);
    const reverted = editReducer(s, { type: "revert", row: existing(1) });
    expect(reverted.deletes.size).toBe(0);

    // The previous state is never mutated.
    expect(s.deletes.has(1)).toBe(true);
    expect(editReducer(s, { type: "clear" })).toEqual(EMPTY_EDITS);
  });

  it("toRowEdits_uses_original_key_values", () => {
    const s = run(
      // The key column itself changes: the WHERE must still use the old key.
      { type: "edit", row: existing(1), col: 0, value: { t: "text", v: "20" }, original: original[1]![0] },
      { type: "edit", row: existing(1), col: 2, value: { t: "null" }, original: original[1]![2] },
      { type: "deleteRow", row: existing(2) },
      { type: "insertRow" },
      { type: "edit", row: added(0), col: 1, value: { t: "text", v: "Dũng" } },
    );
    const edits = toRowEdits(s, {
      keyColumns: ["id"],
      // The table's column names, not the display names (aliases).
      sourceColumns: ["id", "name", "email"],
      original: (i) => original[i],
    });
    expect(edits).toEqual([
      { kind: "delete", key: [{ column: "id", value: { t: "int", v: 3 } }] },
      {
        kind: "update",
        key: [{ column: "id", value: { t: "int", v: 2 } }],
        changes: [
          { column: "id", value: { t: "text", v: "20" } },
          { column: "email", value: { t: "null" } },
        ],
      },
      { kind: "insert", values: [{ column: "name", value: { t: "text", v: "Dũng" } }] },
    ]);
    // A changed column without a source column cannot be written.
    expect(() =>
      toRowEdits(s, { keyColumns: ["id"], sourceColumns: ["id", "name", null], original: (i) => original[i] }),
    ).toThrow();
  });
});
