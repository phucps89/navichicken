import { describe, expect, it } from "vitest";
import type { Table_Serialize, ValidationIssue } from "@/ipc/bindings";
import * as m from "./designModel";
import { designState, table } from "./designTabState.fixtures";
import type { TableDesignState } from "./designTabState";

const base = table.columns[0]!;
const plain = (id: string, name: string) => ({ ...base, id, name, generated: null, auto_increment: false, default: null });
/** Columns a, b, c; PK, index, self FK and check on a. */
const orig: Table_Serialize = {
  ...table,
  columns: [plain("c1", "a"), plain("c2", "b"), plain("c3", "c")],
  primary_key: { id: "pk", name: null, columns: ["a"], unsupported: [] },
  indexes: [{ ...table.indexes[0]!, parts: [{ column: "a", expression: null, length: null, descending: false }] }],
  foreign_keys: [{ ...table.foreign_keys[0]!, columns: ["a"], ref_columns: ["a"] }],
  checks: [{ id: "k1", name: "ck", expression: "a > 0", unsupported: [] }],
};
const names = (t: Table_Serialize) => t.columns.map((c) => c.name);
const state = (draft: Table_Serialize) => ({ ...designState, original: orig, draft });

describe("columns", () => {
  it("newElementId is 32 hex digits", () => {
    expect(m.newElementId()).toMatch(/^[0-9a-f]{32}$/);
  });

  it("addColumn_after_id_inserts_in_place", () => {
    const { draft, id } = m.addColumn(orig, "c1");
    expect(draft.columns.map((c) => c.id)).toEqual(["c1", id, "c2", "c3"]);
    expect(draft.columns[1]).toMatchObject({ name: "", data_type: "", nullable: true });
    expect(m.addColumn(orig).draft.columns[3]!.name).toBe("");
  });

  it("moveColumn_up_down_clamps", () => {
    expect(names(m.moveColumn(orig, "c2", "up"))).toEqual(["b", "a", "c"]);
    expect(names(m.moveColumn(orig, "c2", "down"))).toEqual(["a", "c", "b"]);
    expect(m.moveColumn(orig, "c1", "up")).toBe(orig);
    expect(m.moveColumn(orig, "c3", "down")).toBe(orig);
  });

  it("removeColumn leaves references for validation", () => {
    const d = m.removeColumn(orig, "c1");
    expect(names(d)).toEqual(["b", "c"]);
    expect(d.indexes).toEqual(orig.indexes);
    expect(d.foreign_keys).toEqual(orig.foreign_keys);
  });

  it("a rename carries key references along, never check text", () => {
    const d = m.updateColumn(orig, "c1", { name: "z", id: "other" });
    expect(d.columns[0]).toMatchObject({ id: "c1", name: "z" });
    expect(d.primary_key!.columns).toEqual(["z"]);
    expect(d.indexes[0]!.parts[0]!.column).toBe("z");
    expect(d.foreign_keys[0]).toMatchObject({ columns: ["z"], ref_columns: ["z"] });
    expect(d.checks).toEqual(orig.checks);
    expect(d.referenced_by).toEqual(orig.referenced_by);
  });

  it("leaves ref_columns of a foreign key on another table", () => {
    const fk = { ...orig.foreign_keys[0]!, ref_table: { ...orig.table, name: "other" } };
    const d = m.updateColumn({ ...orig, foreign_keys: [fk] }, "c1", { name: "z" });
    expect(d.foreign_keys[0]).toMatchObject({ columns: ["z"], ref_columns: ["a"] });
  });

  it("refuses a name that would mix up references", () => {
    expect(m.updateColumn(orig, "c1", { name: "b" })).toBe(orig);
    expect(m.updateColumn(orig, "c1", { name: "" })).toBe(orig);
    expect(m.updateColumn(orig, "c2", { name: "a" })).toBe(orig);
    // Nothing references b or c: validation reports the duplicate.
    expect(names(m.updateColumn(orig, "c2", { name: "c" }))).toEqual(["a", "c", "c"]);
  });
});

describe("indexes, foreign keys, checks, options", () => {
  it("adds, updates and removes each", () => {
    const i = m.addIndex(orig);
    expect(i.draft.indexes[1]).toMatchObject({ id: i.id, method: null, parts: [] });
    expect(m.updateIndex(i.draft, i.id, { name: "n" }).indexes[1]!.name).toBe("n");
    expect(m.removeIndex(i.draft, i.id).indexes).toEqual(orig.indexes);

    const f = m.addForeignKey(orig);
    expect(f.draft.foreign_keys[1]).toMatchObject({ on_delete: "no_action", on_update: "no_action" });
    expect(m.updateForeignKey(f.draft, f.id, { name: "n" }).foreign_keys[1]!.name).toBe("n");
    expect(m.removeForeignKey(f.draft, f.id).foreign_keys).toEqual(orig.foreign_keys);

    const k = m.addCheck(orig);
    expect(m.updateCheck(k.draft, k.id, { expression: "b > 1" }).checks[1]!.expression).toBe("b > 1");
    expect(m.removeCheck(k.draft, k.id).checks).toEqual(orig.checks);

    expect(m.setOptions(orig, { comment: "x" }).options).toEqual({ ...orig.options, comment: "x" });
  });

  it("does not update read-only elements, but removes and restores them", () => {
    const ro = <T,>(e: T) => ({ ...e, unsupported: ["x"] });
    const d = {
      ...orig,
      columns: orig.columns.map(ro),
      indexes: orig.indexes.map(ro),
      foreign_keys: orig.foreign_keys.map(ro),
      checks: orig.checks.map(ro),
    };
    expect(m.isReadOnly(d.columns[0]!)).toBe(true);
    expect(m.isReadOnly(orig.columns[0]!)).toBe(false);
    for (const out of [
      m.updateColumn(d, "c1", { name: "z" }),
      m.updateIndex(d, "i1", { name: "z" }),
      m.updateForeignKey(d, "f1", { name: "z" }),
      m.updateCheck(d, "k1", { name: "z" }),
    ])
      expect(out).toBe(d);
    const s = { ...designState, original: d, draft: d };
    for (const [kind, id, remove] of [
      ["column", "c1", m.removeColumn],
      ["index", "i1", m.removeIndex],
      ["foreign_key", "f1", m.removeForeignKey],
      ["check", "k1", m.removeCheck],
    ] as const) {
      const gone = remove(d, id);
      expect(m.removedElements(d, gone).map((r) => r.id)).toEqual([id]);
      expect(m.restoreElement({ ...s, draft: gone }, kind, id).draft).toEqual(d);
    }
    expect(m.isReadOnlyColumn(base)).toBe(true);
    expect(m.isReadOnlyColumn(orig.columns[0]!)).toBe(false);
  });
});

describe("primary key", () => {
  const key = (t: Table_Serialize) => t.primary_key && [t.primary_key.id, t.primary_key.columns];
  const none = { ...orig, primary_key: null };

  it("sets, keeping the id of an existing key, and clears", () => {
    expect(key(m.setPrimaryKey(orig, ["c3", "c2"]))).toEqual(["pk", ["c", "b"]]);
    expect(m.setPrimaryKey(none, ["c2"]).primary_key).toMatchObject({ name: null, columns: ["b"], unsupported: [] });
    expect(m.setPrimaryKey(none, ["c2"]).primary_key!.id).toMatch(/^[0-9a-f]{32}$/);
    expect(m.setPrimaryKey(orig, null).primary_key).toBeNull();
    expect(m.setPrimaryKey(orig, []).primary_key).toBeNull();
    expect(m.setPrimaryKey(none, null)).toBe(none);
  });

  it("toggles a column at the end, and clears with the last one", () => {
    const two = m.togglePrimaryKeyColumn(orig, "c3");
    expect(key(two)).toEqual(["pk", ["a", "c"]]);
    expect(key(m.togglePrimaryKeyColumn(two, "c1"))).toEqual(["pk", ["c"]]);
    expect(m.togglePrimaryKeyColumn(orig, "c1").primary_key).toBeNull();
  });

  it("leaves a read-only key, and refuses a column without its own name", () => {
    const ro = { ...orig, primary_key: { ...orig.primary_key!, unsupported: ["x"] } };
    expect(m.setPrimaryKey(ro, null)).toBe(ro);
    expect(m.setPrimaryKey(ro, ["c2"])).toBe(ro);
    expect(m.togglePrimaryKeyColumn(ro, "c2")).toBe(ro);
    const unnamed = m.addColumn(orig);
    expect(m.togglePrimaryKeyColumn(unnamed.draft, unnamed.id)).toBe(unnamed.draft);
    expect(m.setPrimaryKey(unnamed.draft, [unnamed.id])).toBe(unnamed.draft);
    const twins = m.updateColumn(orig, "c2", { name: "c" });
    expect(m.togglePrimaryKeyColumn(twins, "c2")).toBe(twins);
    expect(m.setPrimaryKey(orig, ["nope"])).toBe(orig);
  });
});

describe("marks, removal and restore", () => {
  it("rename_marks_renamed_not_new", () => {
    const d = m.updateColumn(orig, "c1", { name: "z" });
    // The index, keys and primary key only follow the rename.
    expect([...m.elementMarks(orig, d)]).toEqual([["c1", "renamed"]]);
  });

  it("marks new, changed and moved", () => {
    const added = m.addColumn(orig);
    let d = m.updateColumn(added.draft, "c2", { comment: "x" });
    d = m.updateIndex(d, "i1", { unique: true });
    expect(m.elementMarks(orig, d)).toEqual(
      new Map([
        [added.id, "new"],
        ["c2", "changed"],
        ["i1", "changed"],
      ]),
    );
    expect([...m.elementMarks(orig, m.moveColumn(orig, "c3", "up")).values()]).toEqual(["changed"]);
    expect(m.elementMarks(null, orig).get("c1")).toBe("new");
  });

  it("remove_then_restore_keeps_original_id", () => {
    let d = m.removeColumn(orig, "c2");
    d = m.removeIndex(d, "i1");
    d = m.removeForeignKey(d, "f1");
    d = m.removeCheck(d, "k1");
    d = { ...d, primary_key: null };
    const removed = m.removedElements(orig, d);
    expect(removed.map((r) => `${r.kind}:${r.id}:${r.name}`)).toEqual([
      "column:c2:b",
      "primary_key:pk:PRIMARY KEY",
      "index:i1:ix",
      "foreign_key:f1:fk",
      "check:k1:ck",
    ]);
    const restored = removed.reduce<TableDesignState>((s, r) => m.restoreElement(s, r.kind, r.id), state(d));
    expect(restored.draft).toEqual(orig);
    expect(m.removedElements(null, d)).toEqual([]);
  });

  it("restores a column at its place and keys under the current column names", () => {
    let d = m.removeColumn(orig, "c1");
    expect(names(m.restoreElement(state(d), "column", "c1").draft)).toEqual(["a", "b", "c"]);
    d = m.removeIndex(m.updateColumn(orig, "c1", { name: "z" }), "i1");
    expect(m.restoreElement(state(d), "index", "i1").draft.indexes[0]!.parts[0]!.column).toBe("z");
  });

  it("restore is a no-op for a present or unknown element", () => {
    const s = state(orig);
    expect(m.restoreElement(s, "column", "c1")).toBe(s);
    expect(m.restoreElement(s, "index", "nope")).toBe(s);
  });

  it("resetDraft goes back to the original, or empties a new table", () => {
    const s = state(m.removeColumn(orig, "c1"));
    expect(m.resetDraft(s)).toMatchObject({ draft: orig, convertCharset: null });
    const fresh = m.resetDraft({ ...s, isNew: true, original: null }).draft;
    expect(fresh).toMatchObject({ id: orig.id, table: orig.table, columns: [], primary_key: null, indexes: [] });
    expect(fresh.options.engine).toBeNull();
  });
});

describe("checksMentioningColumn", () => {
  const check = (expression: string) => ({ id: expression, name: "ck", expression, unsupported: [] });
  const found = (expressions: string[], name: string, schema: string | null = null) =>
    m.checksMentioningColumn({ ...orig, table: { ...orig.table, schema }, checks: expressions.map(check) }, name).map((c) => c.id);

  it("matches identifiers, not parts of names or strings", () => {
    const yes = ["a > 0", "(`A` > 0)", "t.a < 5", "coalesce(a,0)>0"];
    const no = ["ab > 0", "data > 0", "b = 'a'", "b = 'it''s a'", "b = 'x\\' a'", "`a b` > 0", "a(b) > 0", "b /* a */ > 0"];
    expect(found([...yes, ...no], "a")).toEqual(yes);
  });

  it("follows PostgreSQL quoting", () => {
    const yes = ['"a" > 0', "A > 0", "b <> 'C:\\' AND a > 0"];
    const no = ['"A" > 0', "(b)::a <> ''"];
    expect(found([...yes, ...no], "a", "public")).toEqual(yes);
  });
});

it("issuesByElement_groups_by_field", () => {
  const issue = (element: string | null, field: string | null, code: string): ValidationIssue => ({ element, field, code, params: {} });
  const map = m.issuesByElement([issue("c1", "name", "x"), issue("c1", "name", "y"), issue("c1", "data_type", "z"), issue(null, "option", "o")]);
  expect([...map].map(([k, v]) => [k, v.map((i) => i.code)])).toEqual([
    ["c1:name", ["x", "y"]],
    ["c1:data_type", ["z"]],
    ["table", ["o"]],
  ]);
});

it("never mutates its input", () => {
  const freeze = <T,>(v: T): T => {
    if (v && typeof v === "object") Object.values(v).forEach(freeze);
    return Object.freeze(v);
  };
  const d = freeze(structuredClone(orig));
  const s = freeze(state(freeze({ ...d, columns: d.columns.slice(1), indexes: [], primary_key: null })));
  m.addColumn(d, "c1");
  m.updateColumn(d, "c1", { name: "z" });
  m.moveColumn(d, "c2", "up");
  m.removeColumn(d, "c1");
  m.setPrimaryKey(d, ["c2"]);
  m.togglePrimaryKeyColumn(d, "c2");
  m.addIndex(d);
  m.updateIndex(d, "i1", { name: "z" });
  m.removeIndex(d, "i1");
  m.addForeignKey(d);
  m.updateForeignKey(d, "f1", { name: "z" });
  m.removeForeignKey(d, "f1");
  m.addCheck(d);
  m.updateCheck(d, "k1", { name: "z" });
  m.removeCheck(d, "k1");
  m.setOptions(d, { comment: "x" });
  m.resetDraft(s);
  m.elementMarks(d, s.draft);
  m.removedElements(d, s.draft);
  m.restoreElement(s, "column", "c1");
  m.restoreElement(s, "index", "i1");
  m.restoreElement(s, "primary_key", "pk");
  m.checksMentioningColumn(d, "a");
  m.issuesByElement(freeze([]));
});
