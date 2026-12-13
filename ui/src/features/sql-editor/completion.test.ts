import { describe, expect, it } from "vitest";
import { buildSchemaMap, completionKey } from "./completion";

describe("completion", () => {
  it("completion_builds_schema_map", () => {
    // MySQL: tables of the database, no schema level.
    expect(
      buildSchemaMap([
        { schema: null, name: "users", columns: ["id", "name"] },
        { schema: null, name: "order", columns: [] },
      ]),
    ).toEqual({ users: ["id", "name"], order: [] });

    // Postgres: every table under its schema, and also unqualified (the
    // backend lists the tables visible on the search path).
    expect(
      buildSchemaMap([
        { schema: "public", name: "orders", columns: ["id", "total"] },
        { schema: "audit", name: "log", columns: ["at"] },
        { schema: "audit", name: "public", columns: ["x"] },
      ]),
    ).toEqual({
      public: { orders: ["id", "total"] },
      audit: { log: ["at"], public: ["x"] },
      orders: ["id", "total"],
      log: ["at"],
    });

    expect(buildSchemaMap([])).toEqual({});
  });

  it("keys the cache by connection and database", () => {
    expect(completionKey("c1", "shop")).toEqual(["completion_schema", "c1:shop"]);
  });
});
