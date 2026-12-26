import type { Table_Serialize } from "@/ipc/bindings";
import type { TableDesignState } from "./designTabState";

const ref = { database: "shop", schema: null, name: "users" };

/** A table using every part of the model, for tests. */
export const table: Table_Serialize = {
  id: "t",
  table: ref,
  columns: [
    {
      id: "c1",
      name: "id",
      data_type: "int",
      nullable: false,
      default: { kind: "literal", value: "1" },
      auto_increment: true,
      identity: null,
      comment: null,
      charset: null,
      collation: null,
      generated: { expression: "1", stored: true },
      on_update: null,
      unsupported: [],
    },
  ],
  primary_key: { id: "pk", name: null, columns: ["id"], unsupported: [] },
  indexes: [
    {
      id: "i1",
      name: "ix",
      parts: [{ column: "id", expression: null, length: null, descending: false }],
      unique: false,
      method: "BTREE",
      is_constraint: false,
      predicate: null,
      unsupported: [],
    },
  ],
  foreign_keys: [
    { id: "f1", name: "fk", columns: ["id"], ref_table: ref, ref_columns: ["id"], on_delete: "cascade", on_update: "no_action", unsupported: [] },
  ],
  checks: [{ id: "k1", name: "ck", expression: "id > 0", unsupported: [] }],
  options: { engine: "InnoDB", charset: null, collation: null, comment: null, auto_increment: 5, tablespace: null, partition: null },
  referenced_by: [{ name: "fk2", table: ref, columns: ["user_id"], ref_columns: ["id"] }],
  has_rows: true,
  unsupported: [],
};

export const designState: TableDesignState = {
  table: ref,
  isNew: false,
  original: table,
  draft: table,
  fingerprint: "f1",
  capabilities: { reorder_columns: true, checks: true, mysql_table_options: true, tablespace: false },
  convertCharset: { charset: "utf8mb4", collation: null },
  lockMode: "safe",
  applied: [],
};
