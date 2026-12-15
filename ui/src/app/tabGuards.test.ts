import { renderHook } from "@testing-library/react";
import { createElement, type ReactNode } from "react";
import { describe, expect, it } from "vitest";
import { defaultTabState } from "@/features/mongo/mongoTabState";
import { TabIdContext, tabsWithUnsavedWork, useTabGuard, useTabGuards } from "./tabGuards";
import type { Tab } from "./tabsStore";

const target = { database: "shop", collection: "orders" };
const sql = (id: string, content: string): Tab => ({ id, kind: "sql", title: id, connId: "c", database: null, content });
const mongo = (id: string, patch: Partial<ReturnType<typeof defaultTabState>>): Tab => ({
  id,
  kind: "mongo_query",
  title: id,
  connId: "m",
  target,
  mongoState: { ...defaultTabState(target), ...patch },
});

describe("tabsWithUnsavedWork", () => {
  it("counts editor text, a Mongo query, an open transaction and pending grid edits", () => {
    const tabs: Tab[] = [
      sql("empty", "  \n"),
      sql("text", "SELECT 1"),
      mongo("mongo-default", {}),
      mongo("mongo-filter", { filter: "{status: 'paid'}" }),
      mongo("mongo-pipeline", { mode: "aggregate", pipeline: "[{$match: {}}]" }),
      { id: "redis", kind: "redis", title: "db0", connId: "r", redisDb: 0 },
      { id: "table", kind: "table", title: "orders", connId: "c" },
      sql("tx", ""),
    ];
    const guards = {
      tx: { view: { inTransaction: true } },
      table: { grid: { pendingEdits: true }, other: { pendingEdits: false } },
      redis: { view: { inTransaction: false, pendingEdits: false } },
    };
    expect(tabsWithUnsavedWork(tabs, guards).map((t) => t.id)).toEqual(["text", "mongo-filter", "mongo-pipeline", "table", "tx"]);
    expect(tabsWithUnsavedWork([sql("empty", ""), mongo("m", { pipeline: " [ ] " })], {})).toEqual([]);
  });
});

describe("useTabGuard", () => {
  it("reports for the tab it is drawn in, follows changes and withdraws on unmount", () => {
    useTabGuards.setState({ guards: {} });
    const wrapper = ({ children }: { children: ReactNode }) => createElement(TabIdContext.Provider, { value: "t1" }, children);
    const flags = () => Object.values(useTabGuards.getState().guards.t1 ?? {});
    const { rerender, unmount } = renderHook((p: { tx: boolean }) => useTabGuard({ inTransaction: p.tx }), {
      wrapper,
      initialProps: { tx: true },
    });
    expect(flags()).toEqual([{ inTransaction: true, pendingEdits: false }]);
    rerender({ tx: false });
    expect(flags()).toEqual([{ inTransaction: false, pendingEdits: false }]);
    unmount();
    expect(useTabGuards.getState().guards).toEqual({});
    // Outside a tab: nothing is reported.
    renderHook(() => useTabGuard({ pendingEdits: true }));
    expect(useTabGuards.getState().guards).toEqual({});
  });
});

