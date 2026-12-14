import { describe, expect, it } from "vitest";
import type { Tab } from "@/app/tabsStore";
import { defaultTabState, serializeTabState } from "@/features/mongo/mongoTabState";
import type { EditorTab_Serialize } from "@/ipc/bindings";
import { fromEditorTab, fromEditorTabs, toEditorTabs } from "./autosave";

describe("editor tab storage", () => {
  it("carries the saved query id both ways", () => {
    const tab = { id: "t", kind: "sql" as const, title: "Q", connId: "c1", database: "shop", content: "SELECT 1", cursor: 2, savedQueryId: "q-1" };
    const stored = { ...toEditorTabs([tab])[0]!, connection_id: "c1", database: "shop", missing_database: null, kind: "sql" as const };
    expect(stored).toMatchObject({ saved_query_id: "q-1" });
    expect(fromEditorTab({ ...stored, saved_query_id: "q-1" })).toEqual(tab);
    expect(toEditorTabs([{ ...tab, savedQueryId: undefined }])[0]!.saved_query_id).toBeNull();
    expect(fromEditorTab({ ...stored, saved_query_id: null })!.savedQueryId).toBeUndefined();
  });

  it("carries a missing database and its dismissed warning both ways", () => {
    const tab = { id: "t", kind: "sql" as const, title: "Q", connId: "c1", database: null, content: "", cursor: 0, savedQueryId: "q-1" };
    const missing = { ...tab, missingDatabase: "gone", missingDismissed: true };
    const stored = { ...toEditorTabs([missing])[0]!, kind: "sql" as const };
    expect(stored).toMatchObject({ missing_database: "gone", missing_dismissed: true });
    expect(fromEditorTab({ ...stored, connection_id: "c1", database: null, saved_query_id: "q-1", missing_database: "gone" })).toEqual(missing);
    // Nothing missing: stored as none, restored without the fields.
    expect(toEditorTabs([tab])[0]).toMatchObject({ missing_database: null, missing_dismissed: false });
    expect(fromEditorTab({ ...stored, connection_id: "c1", database: null, saved_query_id: "q-1", missing_database: null, missing_dismissed: false })).toEqual(tab);
  });

  it("stores SQL tabs as kind sql; restores SQL and Mongo tabs, skipping rows it cannot use", () => {
    const tab = { id: "t", kind: "sql" as const, title: "Q", connId: "c1", database: "shop", content: "SELECT 1", cursor: 2 };
    expect(toEditorTabs([tab])[0]).toMatchObject({ kind: "sql" });
    const state = serializeTabState(defaultTabState({ database: "shop", collection: "orders" }));
    const row = (id: string, kind: string, position: number, content = state): EditorTab_Serialize => ({
      id,
      position,
      title: id,
      connection_id: "c1",
      database: "shop",
      content: kind === "sql" ? "SELECT 1" : content,
      cursor: 0,
      saved_query_id: null,
      missing_database: null,
      missing_dismissed: false,
      kind: kind as EditorTab_Serialize["kind"],
    });
    const restored = fromEditorTabs([
      row("a", "sql", 0),
      row("b", "mongo_query", 1),
      row("c", "mongo_collection", 2),
      // A kind this build does not know (a newer build's tab).
      row("x", "redis_console", 3),
      // Mongo rows whose collection cannot be read back.
      row("y", "mongo_collection", 4, "{garbled"),
      row("z", "mongo_query", 5, JSON.stringify({ target: { database: "shop" } })),
      row("d", "sql", 6),
    ]);
    expect(restored.map((t) => [t.id, t.kind])).toEqual([
      ["a", "sql"],
      ["b", "mongo_query"],
      ["c", "mongo_collection"],
      ["d", "sql"],
    ]);
    expect(fromEditorTab(row("x", "redis_console", 0))).toBeNull();
  });

  it("stores a Mongo tab's state as its content and restores it", () => {
    const target = { database: "shop", collection: "orders" };
    const mongoState = { ...defaultTabState(target), filter: '{status: "paid"}', skip: 10, limit: 5 };
    const collection: Tab = { id: "m", kind: "mongo_collection", title: "orders", connId: "c1", database: "shop", target, mongoState };
    const query: Tab = {
      id: "q",
      kind: "mongo_query",
      title: "Query 1",
      connId: null,
      database: "shop",
      target,
      mongoState: { ...mongoState, mode: "aggregate", pipeline: "[{$limit: 1}]" },
    };
    const stored = toEditorTabs([collection, query]);
    expect(stored).toEqual([
      {
        id: "m",
        position: 0,
        title: "orders",
        connection_id: "c1",
        database: "shop",
        content: serializeTabState(mongoState),
        cursor: 0,
        saved_query_id: null,
        missing_database: null,
        missing_dismissed: false,
        kind: "mongo_collection",
      },
      expect.objectContaining({ id: "q", position: 1, connection_id: null, kind: "mongo_query" }),
    ]);
    const back = fromEditorTabs(stored.map((t) => ({ ...t, connection_id: t.connection_id ?? null, database: t.database ?? null, saved_query_id: null, missing_database: null, kind: t.kind! })));
    expect(back).toEqual([collection, query]);

    // A tab without a state yet is stored with the defaults of its target.
    const fresh: Tab = { id: "f", kind: "mongo_collection", title: "orders", connId: "c1", target };
    expect(toEditorTabs([fresh])[0]!.content).toBe(serializeTabState(defaultTabState(target)));
    // Redis, table and DDL tabs are not stored.
    expect(toEditorTabs([{ id: "r", kind: "redis", title: "db0", connId: "c1", redisDb: 0 }])).toEqual([]);
  });
});
