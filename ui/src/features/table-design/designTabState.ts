import type {
  CharsetChoice_Serialize,
  Check_Serialize,
  Column_Serialize,
  DdlApplyReport_Serialize,
  DesignCapabilities,
  ForeignKey_Serialize,
  GeneratedColumn,
  InboundForeignKey_Serialize,
  Index_Serialize,
  IndexPart_Serialize,
  LockMode,
  PrimaryKey_Serialize,
  SchemaChange_Serialize,
  Table_Serialize,
  TableDesignReload_Serialize,
  TableOptions_Serialize,
  TableRef_Serialize,
} from "@/ipc/bindings";
import { bool, type Guard, isRecord, list, nullable, num, oneOf, parseJson, shape, str } from "@/lib/guards";

/** What a `table_design` tab edits. Autosaved as the tab's `content`. */
export interface TableDesignState {
  table: TableRef_Serialize;
  isNew: boolean;
  /** The table as read from the server; `null` for a new one. */
  original: Table_Serialize | null;
  draft: Table_Serialize;
  fingerprint: string;
  capabilities: DesignCapabilities;
  convertCharset: CharsetChoice_Serialize | null;
  lockMode: LockMode;
  /**
   * The changes of this draft that ran since `original` was read, which
   * decides how a reload merges the draft. `null`: unknown (an apply in
   * flight or with an unknown outcome, or a state saved before this field).
   * Change it only through `beginApply`, `finishApply`, `afterReload` and
   * `resolveSwaps`.
   */
  applied: SchemaChange_Serialize[] | null;
  /** Ids of the columns whose "expression" toggle is on while they have no default. */
  expressionDefaults?: string[];
}

/**
 * The state to store before `apply_table_changes` is called: the log is
 * unknown until it returns. Keep `state.applied` for `finishApply`, and
 * save (`flushTabs`) before the call.
 */
export function beginApply(state: TableDesignState): TableDesignState {
  return { ...state, applied: null };
}

/**
 * The state once the apply call returned: the log from before plus what ran.
 * It is never emptied here, not even on a full success: `[]` comes only with
 * a new `original` (`afterReload`, a fresh load), so a crash or a failed
 * reload leaves a log that still matches the old one. `before` is `applied`
 * as it was before `beginApply`; `report` is `null` when the call ran nothing
 * (an error, blocked, or waiting for confirmation).
 */
export function finishApply(
  state: TableDesignState,
  before: TableDesignState["applied"],
  report: DdlApplyReport_Serialize | null,
): TableDesignState {
  if (!report) return { ...state, applied: before };
  return { ...state, applied: before && report.applied && [...before, ...report.applied] };
}

/**
 * The state after `reload_table_design`: the server's table (so an existing
 * one), the merged draft, nothing run since. While the merge reports a swap
 * that may have run, the log stays unknown (`null`), so every later reload,
 * after a restart too, raises it again until `resolveSwaps` (Task 19 C1).
 */
export function afterReload(state: TableDesignState, reload: TableDesignReload_Serialize): TableDesignState {
  const { table: original, fingerprint, capabilities } = reload.design;
  const swap = reload.conflicts.some((c) => c.reason.kind === "swap_may_have_run");
  return { ...state, table: original.table, isNew: false, original, draft: reload.draft, fingerprint, capabilities, applied: swap ? null : [] };
}

/** The user kept or dropped (with `draft`) the swaps that may have run: nothing ran since `original` was read. */
export function resolveSwaps(state: TableDesignState, draft = state.draft): TableDesignState {
  return { ...state, draft, applied: [] };
}

export function serializeDesignState(s: TableDesignState): string {
  return JSON.stringify(s);
}

const strings = list(str);
const tableRef = shape<TableRef_Serialize>({ database: str, schema: nullable(str), name: str });
const fkAction = oneOf("no_action", "restrict", "cascade", "set_null", "set_default");
const column = shape<Column_Serialize>({
  id: str,
  name: str,
  data_type: str,
  nullable: bool,
  default: nullable(
    (v) => isRecord(v) && ((v.kind === "literal" && str(v.value)) || (v.kind === "expression" && str(v.sql))) === true,
  ),
  auto_increment: bool,
  identity: nullable(oneOf("always", "by_default")),
  comment: nullable(str),
  charset: nullable(str),
  collation: nullable(str),
  generated: nullable(shape<GeneratedColumn>({ expression: str, stored: bool })),
  on_update: nullable(str),
  unsupported: strings,
});
const table = shape<Table_Serialize>({
  id: str,
  table: tableRef,
  columns: list(column),
  primary_key: nullable(shape<PrimaryKey_Serialize>({ id: str, name: nullable(str), columns: strings, unsupported: strings })),
  indexes: list(
    shape<Index_Serialize>({
      id: str,
      name: str,
      parts: list(shape<IndexPart_Serialize>({ column: nullable(str), expression: nullable(str), length: nullable(num), descending: bool })),
      unique: bool,
      method: nullable(str),
      is_constraint: bool,
      predicate: nullable(str),
      unsupported: strings,
    }),
  ),
  foreign_keys: list(
    shape<ForeignKey_Serialize>({
      id: str,
      name: str,
      columns: strings,
      ref_table: tableRef,
      ref_columns: strings,
      on_delete: fkAction,
      on_update: fkAction,
      unsupported: strings,
    }),
  ),
  checks: list(shape<Check_Serialize>({ id: str, name: str, expression: str, unsupported: strings })),
  options: shape<TableOptions_Serialize>({
    engine: nullable(str),
    charset: nullable(str),
    collation: nullable(str),
    comment: nullable(str),
    auto_increment: nullable(num),
    tablespace: nullable(str),
    partition: nullable(str),
  }),
  referenced_by: list(shape<InboundForeignKey_Serialize>({ name: str, table: tableRef, columns: strings, ref_columns: strings })),
  has_rows: nullable(bool),
  unsupported: strings,
});

// shortcut: a logged change is checked only as far as its kind and target (the
// UI never reads inside; the server rejects a malformed one on reload).
const change: Guard = (v) => {
  if (!isRecord(v)) return false;
  switch (v.kind) {
    case "create_table":
      return table(v.table);
    case "drop_table":
      return tableRef(v.table);
    case "rename_table":
      return tableRef(v.from) && str(v.to);
    case "alter_table":
      return tableRef(v.table) && isRecord(v.change) && str(v.change.kind);
    default:
      return false;
  }
};

const designState = shape<TableDesignState>({
  table: tableRef,
  isNew: bool,
  original: nullable(table),
  draft: table,
  fingerprint: str,
  capabilities: shape<DesignCapabilities>({ reorder_columns: bool, checks: bool, mysql_table_options: bool, tablespace: bool }),
  convertCharset: nullable(shape<CharsetChoice_Serialize>({ charset: str, collation: nullable(str) })),
  lockMode: oneOf("safe", "allow_locking"),
  applied: nullable(list(change)),
  expressionDefaults: (v) => v === undefined || strings(v),
});

/** A stored state read back; `null` when it is not one. Never throws. */
export function parseDesignState(text: string): TableDesignState | null {
  const raw = parseJson(text);
  if (!isRecord(raw)) return null;
  // Saved before `applied` existed: unknown.
  const state = { ...raw, applied: raw.applied === undefined ? null : raw.applied };
  if (!designState(state)) return null;
  const parsed = state as unknown as TableDesignState;
  // A new table is exactly one without an original.
  if (parsed.isNew !== (parsed.original === null)) return null;
  // "Run with lock" was consent for one apply, not for the next session.
  return { ...parsed, lockMode: "safe" };
}
