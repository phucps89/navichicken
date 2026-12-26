import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it } from "vitest";
import { type Tab, useTabs } from "@/app/tabsStore";
import type { ObjectEditState } from "@/features/object-editor/objectEditState";
import { beginApply } from "@/features/table-design/designTabState";
import { designState } from "@/features/table-design/designTabState.fixtures";
import { defaultTabState, serializeTabState } from "@/features/mongo/mongoTabState";
import type { EditorTab_Deserialize, EditorTab_Serialize } from "@/ipc/bindings";
import { flushTabs, fromEditorTab, fromEditorTabs, restoreTabs, scheduleSave, toEditorTabs } from "./autosave";

afterEach(() => {
  useTabs.getState().restore(null, []);
  clearMocks();
});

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

describe("design and object tab storage", () => {
  const objectEdit: ObjectEditState = {
    mode: "new",
    edit: { original: null, kind: "View", database: "shop", schema: null, text: "CREATE VIEW v AS SELECT 1", original_fingerprint: null },
  };
  const design: Tab = { id: "d", kind: "table_design", title: "Design: users", connId: "c1", database: "shop", design: designState };
  const object: Tab = { id: "o", kind: "object_edit", title: "New object", connId: "c1", database: "shop", objectEdit };
  const row = (t: EditorTab_Deserialize) => t as EditorTab_Serialize;

  it("autosave_persists_and_restores_design_and_object_tabs", () => {
    const stored = toEditorTabs([design, object]);
    expect(stored.map((t) => [t.kind, t.database, t.position])).toEqual([
      ["table_design", "shop", 0],
      ["object_edit", "shop", 1],
    ]);
    expect(fromEditorTabs(stored.map(row))).toEqual([
      { ...design, restored: true },
      { ...object, restored: true },
    ]);
    // An unreadable draft is skipped; the others are restored.
    const [d, o] = stored.map(row);
    expect(fromEditorTabs([{ ...d!, content: "{garbled" }, o!]).map((t) => t.id)).toEqual(["o"]);
    expect(fromEditorTabs([d!, { ...o!, content: "{}" }]).map((t) => t.id)).toEqual(["d"]);
  });

  it("does not store a designer or object tab without its state", () => {
    const tabs: Tab[] = [{ ...design, design: undefined }, { ...object, objectEdit: undefined }, design];
    expect(toEditorTabs(tabs).map((t) => [t.id, t.kind, t.position])).toEqual([["d", "table_design", 0]]);
  });

  it("autosave_restores_null_applied_saved_mid_apply", async () => {
    let saved: EditorTab_Serialize[] = [];
    mockIPC((cmd, args) => {
      if (cmd === "save_tabs") saved = (args as { tabs: EditorTab_Serialize[] }).tabs;
      return null;
    });
    useTabs.getState().restore("p1", [design]);
    useTabs.getState().update("d", { design: beginApply(designState) });
    scheduleSave();
    await flushTabs();
    expect(fromEditorTabs(saved)[0]!.design!.applied).toBeNull();
  });
});

describe("saving", () => {
  const sql: Tab = { id: "good", kind: "sql", title: "Q", connId: "c1", database: null, content: "SELECT 1", cursor: 0 };

  it("autosave_keeps_a_stored_row_it_could_not_restore", async () => {
    const corrupt = { ...toEditorTabs([sql])[0]!, id: "bad", kind: "table_design", content: "{garbled" } as EditorTab_Serialize;
    let rows = [corrupt, toEditorTabs([sql])[0] as EditorTab_Serialize];
    // The backend's replace: every row goes except the kept ones.
    mockIPC((cmd, args) => {
      if (cmd !== "save_tabs") return null;
      const { tabs, keep } = args as { tabs: EditorTab_Serialize[]; keep: string[] };
      rows = [...rows.filter((r) => keep.includes(r.id)), ...tabs];
      return null;
    });
    restoreTabs("p1", rows);
    expect(useTabs.getState().tabs.map((t) => t.id)).toEqual(["good"]);
    useTabs.getState().update("good", { content: "SELECT 2" });
    scheduleSave();
    await flushTabs();
    restoreTabs("p1", rows);
    expect(rows.find((r) => r.id === "bad")).toEqual(corrupt);
    expect(useTabs.getState().unreadable).toEqual(["bad"]);
    expect(useTabs.getState().tabs.map((t) => t.content)).toEqual(["SELECT 2"]);
  });

  it("flushTabs says whether the latest tabs are stored", async () => {
    let fail = true;
    mockIPC(() => {
      if (fail) throw { code: "profile.db", params: {}, detail: null };
      return null;
    });
    useTabs.getState().restore("p1", [sql]);
    scheduleSave();
    await expect(flushTabs()).resolves.toBe(false);
    // Nothing pending: the last save's outcome still stands.
    await expect(flushTabs()).resolves.toBe(false);
    fail = false;
    scheduleSave();
    await expect(flushTabs()).resolves.toBe(true);
  });
});
