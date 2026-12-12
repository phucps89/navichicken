import { beforeEach, describe, expect, it } from "vitest";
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

  it("restore replaces the tabs and remembers whose they are", () => {
    useTabs.getState().open({ kind: "sql", title: "Query 1", connId: "c1" });
    useTabs.getState().restore("p2", [{ id: "x", kind: "sql", title: "Old", connId: null, content: "SELECT 2" }]);
    expect(useTabs.getState()).toMatchObject({ profileId: "p2", activeId: "x" });
    expect(useTabs.getState().tabs.map((t) => t.id)).toEqual(["x"]);
  });
});
