import { describe, expect, it } from "vitest";
import type { EditorTab_Serialize } from "@/ipc/bindings";
import { fromEditorTab, fromEditorTabs, toEditorTabs } from "./autosave";

describe("editor tab storage", () => {
  it("carries the saved query id both ways", () => {
    const tab = { id: "t", kind: "sql" as const, title: "Q", connId: "c1", database: "shop", content: "SELECT 1", cursor: 2, savedQueryId: "q-1" };
    const stored = { ...toEditorTabs([tab])[0]!, connection_id: "c1", database: "shop", missing_database: null, kind: "sql" as const };
    expect(stored).toMatchObject({ saved_query_id: "q-1" });
    expect(fromEditorTab({ ...stored, saved_query_id: "q-1" })).toEqual(tab);
    expect(toEditorTabs([{ ...tab, savedQueryId: undefined }])[0]!.saved_query_id).toBeNull();
    expect(fromEditorTab({ ...stored, saved_query_id: null }).savedQueryId).toBeUndefined();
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

  it("stores SQL tabs as kind sql and restores only those", () => {
    const tab = { id: "t", kind: "sql" as const, title: "Q", connId: "c1", database: "shop", content: "SELECT 1", cursor: 2 };
    expect(toEditorTabs([tab])[0]).toMatchObject({ kind: "sql" });
    const row = (id: string, kind: EditorTab_Serialize["kind"], position: number): EditorTab_Serialize => ({
      id,
      position,
      title: id,
      connection_id: "c1",
      database: "shop",
      content: kind === "sql" ? "SELECT 1" : "{}",
      cursor: 0,
      saved_query_id: null,
      missing_database: null,
      missing_dismissed: false,
      kind,
    });
    const restored = fromEditorTabs([row("a", "sql", 0), row("b", "mongo_query", 1), row("c", "mongo_collection", 2), row("d", "sql", 3)]);
    expect(restored.map((t) => [t.id, t.kind])).toEqual([
      ["a", "sql"],
      ["d", "sql"],
    ]);
  });
});
