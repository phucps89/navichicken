import { describe, expect, it } from "vitest";
import type { DdlApplyReport_Serialize, SchemaChange_Serialize, Table_Serialize, TableDesignReload_Serialize } from "@/ipc/bindings";
import { afterReload, beginApply, finishApply, parseDesignState, serializeDesignState } from "./designTabState";
import { designState, table } from "./designTabState.fixtures";

const dropped: SchemaChange_Serialize = { kind: "drop_table", table: table.table };
const renamed: SchemaChange_Serialize = { kind: "rename_table", from: table.table, to: "members" };
const report = (patch: Partial<DdlApplyReport_Serialize>): DdlApplyReport_Serialize => ({
  executed: 1,
  total: 1,
  failure: null,
  warnings: [],
  applied: [dropped],
  ...patch,
});
const failure = {} as NonNullable<DdlApplyReport_Serialize["failure"]>;

/** `v` with the value at `path` replaced (`undefined` removes it). */
function withAt(v: unknown, path: (string | number)[], value: unknown): unknown {
  const copy = structuredClone(v) as Record<string | number, unknown>;
  const [head, ...rest] = path;
  if (head === undefined) return value;
  if (rest.length === 0 && value === undefined) delete copy[head];
  else copy[head] = withAt(copy[head], rest, value);
  return copy;
}

describe("designTabState", () => {
  it("designTabState_roundtrip_and_tolerates_garbage", () => {
    for (const applied of [[], [dropped, renamed], null]) {
      const state = { ...designState, applied };
      expect(parseDesignState(serializeDesignState(state))).toEqual(state);
    }
    const stored = JSON.parse(serializeDesignState(designState)) as unknown;
    // A state saved before `applied` existed: unknown, not "nothing ran".
    expect(parseDesignState(JSON.stringify(withAt(stored, ["applied"], undefined)))!.applied).toBeNull();

    for (const text of ["", "{garbled", "null", "[]", '"x"', "{}"]) expect(parseDesignState(text)).toBeNull();
    const broken: [(string | number)[], unknown][] = [
      [["draft"], undefined],
      [["fingerprint"], 1],
      [["isNew"], "no"],
      [["lockMode"], "force"],
      [["original"], undefined],
      [["table", "schema"], 3],
      [["capabilities", "checks"], null],
      [["convertCharset"], "utf8mb4"],
      [["applied"], "none"],
      [["applied"], [{ kind: "explode" }]],
      [["draft", "columns"], {}],
      [["draft", "columns", 0, "nullable"], "yes"],
      [["draft", "columns", 0, "name"], undefined],
      [["draft", "indexes", 0, "parts", 0, "descending"], 1],
      [["draft", "foreign_keys", 0, "on_delete"], "explode"],
      [["draft", "options", "auto_increment"], "5"],
      [["original", "primary_key", "columns"], [1]],
    ];
    for (const [path, value] of broken) {
      expect(parseDesignState(JSON.stringify(withAt(stored, path, value))), path.join(".")).toBeNull();
    }
  });

  it("begin_apply_forgets_the_log", () => {
    expect(beginApply({ ...designState, applied: [dropped] }).applied).toBeNull();
  });

  it("finish_apply_keeps_the_log_rules", () => {
    const inFlight = beginApply(designState);
    const partial = report({ executed: 1, total: 2, failure, applied: [renamed] });
    expect(finishApply(inFlight, [dropped], partial).applied).toEqual([dropped, renamed]);
    expect(finishApply(inFlight, [], report({})).applied).toEqual([]);
    expect(finishApply(inFlight, [dropped], report({})).applied).toEqual([]);
    // Unknown outcome: null, whether or not the report names a failure.
    expect(finishApply(inFlight, [dropped], report({ applied: null, failure })).applied).toBeNull();
    expect(finishApply(inFlight, [], report({ applied: null })).applied).toBeNull();
    // A log already unknown stays so until a reload.
    expect(finishApply(inFlight, null, partial).applied).toBeNull();
    // The call ran nothing (refused, blocked, not confirmed): the log from before.
    expect(finishApply(inFlight, [dropped], null).applied).toEqual([dropped]);
    expect(finishApply(inFlight, null, null).applied).toBeNull();
  });

  it("after_reload_takes_the_server_table_and_empties_the_log", () => {
    const fresh: Table_Serialize = { ...table, has_rows: false };
    const merged: Table_Serialize = { ...table, has_rows: true };
    const reload: TableDesignReload_Serialize = {
      design: { table: fresh, fingerprint: "f2", server: { product: "my_sql", major: 8, minor: 0, patch: 36 }, capabilities: designState.capabilities },
      draft: merged,
      conflicts: [],
    };
    const next = afterReload(beginApply(designState), reload);
    expect(next).toEqual({ ...designState, original: fresh, draft: merged, fingerprint: "f2", applied: [] });
  });
});
