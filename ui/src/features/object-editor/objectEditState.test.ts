import { describe, expect, it } from "vitest";
import { type ObjectEditState, parseObjectEdit, serializeObjectEdit } from "./objectEditState";

const state: ObjectEditState = {
  mode: "edit",
  edit: {
    original: { kind: "View", database: "shop", schema: null, name: "v", parent: null, signature: null },
    kind: "View",
    database: "shop",
    schema: null,
    text: "CREATE VIEW v AS SELECT 1",
    original_fingerprint: "abc",
  },
};

describe("objectEditState", () => {
  it("objectEditState_roundtrip", () => {
    expect(parseObjectEdit(serializeObjectEdit(state))).toEqual(state);
    const created: ObjectEditState = { mode: "new", edit: { ...state.edit, original: null, original_fingerprint: null } };
    expect(parseObjectEdit(serializeObjectEdit(created))).toEqual(created);
    // A draft saved before the fingerprint existed.
    const old = { ...state.edit, original_fingerprint: undefined };
    expect(parseObjectEdit(JSON.stringify({ mode: "edit", edit: old }))!.edit.original_fingerprint).toBeNull();

    for (const text of ["", "{garbled", "null", "[]", "{}"]) expect(parseObjectEdit(text)).toBeNull();
    for (const bad of [
      { ...state, mode: "drop" },
      // `mode` and `edit.original` must agree.
      { ...state, mode: "new" },
      { ...state, edit: { ...state.edit, original: null } },
      { ...state, edit: { ...state.edit, text: 1 } },
      { ...state, edit: { ...state.edit, kind: "Widget" } },
      { ...state, edit: { ...state.edit, database: undefined } },
      { ...state, edit: { ...state.edit, original: { name: "v" } } },
      { ...state, edit: { ...state.edit, original_fingerprint: 1 } },
    ]) {
      expect(parseObjectEdit(JSON.stringify(bad))).toBeNull();
    }
  });
});
