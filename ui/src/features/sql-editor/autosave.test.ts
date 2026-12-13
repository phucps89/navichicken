import { describe, expect, it } from "vitest";
import { fromEditorTab, toEditorTabs } from "./autosave";

describe("editor tab storage", () => {
  it("carries the saved query id both ways", () => {
    const tab = { id: "t", kind: "sql" as const, title: "Q", connId: "c1", database: "shop", content: "SELECT 1", cursor: 2, savedQueryId: "q-1" };
    const stored = { ...toEditorTabs([tab])[0]!, connection_id: "c1", database: "shop" };
    expect(stored).toMatchObject({ saved_query_id: "q-1" });
    expect(fromEditorTab({ ...stored, saved_query_id: "q-1" })).toEqual(tab);
    expect(toEditorTabs([{ ...tab, savedQueryId: undefined }])[0]!.saved_query_id).toBeNull();
    expect(fromEditorTab({ ...stored, saved_query_id: null }).savedQueryId).toBeUndefined();
  });
});
