import { beforeEach, describe, expect, it } from "vitest";
import { defaultTabState } from "@/features/mongo/mongoTabState";
import type { ObjectEditState } from "@/features/object-editor/objectEditState";
import { designState } from "@/features/table-design/designTabState.fixtures";
import { useTabs } from "./tabsStore";

const users = { database: "shop", schema: null, name: "users" };

beforeEach(() => {
  useTabs.getState().restore(null, []);
});

describe("tabsStore", () => {
  it("tabsStore_open_close_activate", () => {
    const s = () => useTabs.getState();
    const a = s().open({ kind: "sql", title: "Query 1", connId: "c1", database: "shop", content: "" });
    const b = s().open({ kind: "sql", title: "Query 2", connId: "c1" });
    expect(s().tabs.map((t) => t.id)).toEqual([a, b]);
    expect(s().activeId).toBe(b);

    s().activate(a);
    expect(s().activeId).toBe(a);

    s().update(a, { content: "SELECT 1", cursor: 8 });
    expect(s().tabs[0]).toMatchObject({ id: a, kind: "sql", content: "SELECT 1", cursor: 8, database: "shop" });

    // The same table opens once: opening it again activates the open tab.
    const t1 = s().open({ kind: "table", title: "users", connId: "c1", table: users });
    const t2 = s().open({ kind: "table", title: "users", connId: "c1", table: { ...users } });
    expect(t2).toBe(t1);
    expect(s().tabs).toHaveLength(3);
    expect(s().activeId).toBe(t1);

    // Closing the active tab activates its neighbour (right, else left).
    s().activate(b);
    s().close(b);
    expect(s().tabs.map((t) => t.id)).toEqual([a, t1]);
    expect(s().activeId).toBe(t1);
    s().close(t1);
    expect(s().activeId).toBe(a);

    // Closing an inactive tab keeps the active one.
    const c = s().open({ kind: "sql", title: "Query 3", connId: "c2" });
    s().activate(a);
    s().close(c);
    expect(s().activeId).toBe(a);

    s().close(a);
    expect(s().tabs).toEqual([]);
    expect(s().activeId).toBeNull();
  });

  it("tabsStore_reuses_redis_and_collection_tabs", () => {
    const s = () => useTabs.getState();
    // One Redis tab per (connection, database).
    const db0 = s().open({ kind: "redis", title: "db0", connId: "r1", redisDb: 0 });
    const db1 = s().open({ kind: "redis", title: "db1", connId: "r1", redisDb: 1 });
    const other = s().open({ kind: "redis", title: "db0", connId: "r2", redisDb: 0 });
    expect(new Set([db0, db1, other]).size).toBe(3);
    s().activate(db1);
    expect(s().open({ kind: "redis", title: "db0", connId: "r1", redisDb: 0 })).toBe(db0);
    expect(s().activeId).toBe(db0);

    // One collection tab per (connection, target), whatever the key order of the target.
    const orders = s().open({ kind: "mongo_collection", title: "orders", connId: "m1", target: { database: "shop", collection: "orders" } });
    const again = s().open({ kind: "mongo_collection", title: "orders", connId: "m1", target: { collection: "orders", database: "shop" } });
    expect(again).toBe(orders);
    const otherDb = s().open({ kind: "mongo_collection", title: "orders", connId: "m1", target: { database: "crm", collection: "orders" } });
    const otherConn = s().open({ kind: "mongo_collection", title: "orders", connId: "m2", target: { database: "shop", collection: "orders" } });
    expect(new Set([orders, otherDb, otherConn]).size).toBe(3);

    // Query tabs are never reused, even on the same collection.
    const target = { database: "shop", collection: "orders" };
    const q1 = s().open({ kind: "mongo_query", title: "Query 1", connId: "m1", target });
    const q2 = s().open({ kind: "mongo_query", title: "Query 1", connId: "m1", target });
    expect(q1).not.toBe(q2);
    expect(s().tabs).toHaveLength(8);
  });

  it("restore replaces the tabs and remembers whose they are", () => {
    useTabs.getState().open({ kind: "sql", title: "Query 1", connId: "c1" });
    useTabs.getState().restore("p2", [{ id: "x", kind: "sql", title: "Old", connId: null, content: "SELECT 2" }]);
    expect(useTabs.getState()).toMatchObject({ profileId: "p2", activeId: "x" });
    expect(useTabs.getState().tabs.map((t) => t.id)).toEqual(["x"]);
  });
});

describe("closing several tabs", () => {
  const s = () => useTabs.getState();
  const ids = () => s().tabs.map((t) => t.title);
  beforeEach(() => {
    for (const title of ["A", "B", "C", "D"]) s().open({ kind: "sql", title, connId: "c1" });
  });
  const idOf = (title: string) => s().tabs.find((t) => t.title === title)!.id;

  it("close others keeps only that tab and activates it", () => {
    s().activate(idOf("D"));
    s().closeOthers(idOf("B"));
    expect(ids()).toEqual(["B"]);
    expect(s().activeId).toBe(idOf("B"));
  });

  it("close to the right keeps the active tab when it survives, else activates the clicked one", () => {
    s().activate(idOf("A"));
    s().closeToRight(idOf("B"));
    expect(ids()).toEqual(["A", "B"]);
    expect(s().activeId).toBe(idOf("A"));

    s().open({ kind: "sql", title: "E", connId: "c1" }); // E is active
    s().closeToRight(idOf("A"));
    expect(ids()).toEqual(["A"]);
    expect(s().activeId).toBe(idOf("A"));
  });

  it("close to the left keeps the clicked tab and those after it", () => {
    s().activate(idOf("A"));
    s().closeToLeft(idOf("C"));
    expect(ids()).toEqual(["C", "D"]);
    expect(s().activeId).toBe(idOf("C"));
  });

  it("move puts a tab at the given position, clamped; the active tab is unchanged", () => {
    s().activate(idOf("B"));
    s().move(idOf("A"), 2);
    expect(ids()).toEqual(["B", "C", "A", "D"]);
    s().move(idOf("D"), 0);
    expect(ids()).toEqual(["D", "B", "C", "A"]);
    s().move(idOf("B"), 99);
    expect(ids()).toEqual(["D", "C", "A", "B"]);
    s().move("nope", 0);
    expect(ids()).toEqual(["D", "C", "A", "B"]);
    expect(s().activeId).toBe(idOf("B"));
  });

  it("close all empties the strip; unknown ids change nothing", () => {
    s().closeOthers("nope");
    s().closeToRight("nope");
    s().closeToLeft("nope");
    expect(ids()).toEqual(["A", "B", "C", "D"]);
    s().closeAll();
    expect(s().tabs).toEqual([]);
    expect(s().activeId).toBeNull();
  });
  it("a Mongo tab's target is kept in one place: tab.target and mongoState.target never drift", () => {
    const s = () => useTabs.getState();
    const orders = { database: "shop", collection: "orders" };
    const items = { database: "crm", collection: "items" };
    const id = s().open({ kind: "mongo_query", title: "Query 1", connId: "m1", database: "shop", target: orders, mongoState: defaultTabState(orders) });
    const tab = () => s().tabs.find((t) => t.id === id)!;

    // Query bar edits: only the texts change.
    s().updateMongoState(id, { filter: "{a: 1}", skip: 5 });
    expect(tab().mongoState).toMatchObject({ filter: "{a: 1}", skip: 5, target: orders });
    expect(tab().target).toEqual(orders);

    // A new target, however it is set, lands in both (and the tab's database follows).
    s().updateMongoState(id, { target: items });
    expect(tab()).toMatchObject({ target: items, database: "crm", mongoState: { target: items, filter: "{a: 1}" } });
    s().update(id, { mongoState: { ...tab().mongoState!, target: orders } });
    expect(tab()).toMatchObject({ target: orders, database: "shop", mongoState: { target: orders } });
    s().update(id, { target: items });
    expect(tab()).toMatchObject({ target: items, database: "crm", mongoState: { target: items } });

    // A tab opened with only a target gets a state on it.
    const bare = s().open({ kind: "mongo_collection", title: "orders", connId: "m1", target: orders });
    s().updateMongoState(bare, { filter: "{b: 2}" });
    expect(s().tabs.find((t) => t.id === bare)!.mongoState).toEqual({ ...defaultTabState(orders), filter: "{b: 2}" });
  });
});

describe("design and object tabs", () => {
  const s = () => useTabs.getState();
  const design = (name: string, isNew = false) => ({ ...designState, isNew, table: { ...designState.table, name } });

  it("tabsStore_reuses_design_tab_per_table_but_not_new_tables", () => {
    const open = (connId: string, d: typeof designState) => s().open({ kind: "table_design", title: "d", connId, design: d });
    const first = open("c1", design("users"));
    expect(open("c1", design("users"))).toBe(first);
    expect(open("c2", design("users"))).not.toBe(first);
    expect(open("c1", design("orders"))).not.toBe(first);
    const created = open("c1", design("users", true));
    expect(created).not.toBe(first);
    expect(open("c1", design("users", true))).not.toBe(created);
    expect(s().tabs).toHaveLength(5);
  });

  it("tabsStore_reuses_object_tab_per_original_object", () => {
    const original = { kind: "Trigger" as const, database: "shop", schema: "public", name: "touch", parent: "users", signature: null };
    const edit = { original, kind: original.kind, database: "shop", schema: "public", text: "x", original_fingerprint: null };
    const open = (state: ObjectEditState) => s().open({ kind: "object_edit", title: "o", connId: "c1", objectEdit: state });
    const first = open({ mode: "edit", edit });
    expect(open({ mode: "edit", edit: { ...edit, text: "y" } })).toBe(first);
    // The same trigger name on another table is another object.
    expect(open({ mode: "edit", edit: { ...edit, original: { ...original, parent: "orders" } } })).not.toBe(first);
    // Postgres overloads: the same name with another signature.
    const fn = { ...original, kind: "Function" as const, parent: null, signature: "integer" };
    const overload = (signature: string) => open({ mode: "edit", edit: { ...edit, kind: fn.kind, original: { ...fn, signature } } });
    expect(overload("integer")).toBe(overload("integer"));
    expect(overload("text")).not.toBe(overload("integer"));
    const fresh: ObjectEditState = { mode: "new", edit: { ...edit, original: null } };
    expect(open(fresh)).not.toBe(open(fresh));
  });
});
