import { describe, expect, it } from "vitest";
import type { DataSourceKind, ObjectKind } from "@/ipc/bindings";
import fixtures from "./objectTemplates.fixtures.json";
import { templateFor } from "./objectTemplates";

const mysql = { database: "shop", schema: null };
const pg = { database: "app", schema: "s" };

describe("objectTemplates", () => {
  it("templateFor_each_engine_and_kind", () => {
    for (const [kind, ctx] of [["MySql", mysql], ["Postgres", pg]] as [DataSourceKind, typeof pg][]) {
      for (const [objectKind, text] of Object.entries(fixtures[kind as "MySql" | "Postgres"])) {
        // The drivers' guard tests read the same file.
        expect(templateFor(kind, objectKind as ObjectKind, ctx)).toBe(text);
      }
    }
    expect(templateFor("MySql", "Procedure", mysql)).not.toContain("DELIMITER");
    expect(templateFor("Postgres", "Function", pg)).toContain("LANGUAGE plpgsql");
  });

  it("never replaces an existing object, and quotes the names it is given", () => {
    for (const kind of ["View", "Procedure", "Function", "Trigger"] as const) {
      expect(templateFor("MySql", kind, mysql)).not.toContain("OR REPLACE");
      expect(templateFor("Postgres", kind, pg)).not.toContain("OR REPLACE");
    }
    expect(templateFor("Postgres", "View", { database: "app", schema: 'a"b' })).toContain('"a""b".new_view');
    expect(templateFor("MySql", "Trigger", { ...mysql, table: "a`b" })).toContain("ON `a``b`");
  });
});
