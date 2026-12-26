import { mockIPC } from "@tauri-apps/api/mocks";
import { act, cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { useSessions } from "@/features/connections/sessionStore";
import { GatedCallHost } from "@/features/safety/ConfirmDialog";
import { useGatedDialogs } from "@/features/safety/useGatedCall";
import { i18n } from "@/i18n";
import type {
  ConnectionView_Serialize,
  DdlApplyReport_Serialize,
  DdlStatement_Serialize,
  DesignRequest_Serialize,
  EditorTab_Deserialize,
  Environment,
  GatedOutcome_Serialize,
  MergeConflict,
  SchemaChange_Serialize,
  Table_Serialize,
  TableDesignReload_Serialize,
  TablePreview_Serialize,
} from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { designState, table } from "./designTabState.fixtures";
import { parseDesignState, serializeDesignState, type TableDesignState } from "./designTabState";
import { TableDesignTab } from "./TableDesignTab";

const t = i18n.getFixedT("en");

const base = { ...table.columns[0]!, auto_increment: false, default: null, generated: null, nullable: true };
const original: Table_Serialize = {
  ...table,
  columns: [
    { ...base, id: "c1", name: "id", data_type: "int" },
    { ...base, id: "c2", name: "note", data_type: "text" },
  ],
  indexes: [],
  foreign_keys: [],
  checks: [],
  referenced_by: [],
};
const draft: Table_Serialize = { ...original, columns: [original.columns[0]!, { ...original.columns[1]!, nullable: false }] };
const start: TableDesignState = { ...designState, original, draft, convertCharset: null };

const stmt = (sql: string, over: Partial<DdlStatement_Serialize> = {}): DdlStatement_Serialize => ({
  sql,
  impact: "in_place",
  data_loss: false,
  explain_key: "mysql_add_index",
  params: { index: "ix" },
  transactional: false,
  requires_lock: false,
  cleanup_on_failure: null,
  no_lock_timeout: false,
  changes: [0],
  ...over,
});
const alterNote: SchemaChange_Serialize = {
  kind: "alter_table",
  table: original.table,
  has_rows: true,
  change: { kind: "alter_column", from: original.columns[1]!, to: draft.columns[1]!, position: null },
  group: null,
};
const S1 = "ALTER TABLE `users` MODIFY `note` text NOT NULL, ALGORITHM=INPLACE, LOCK=NONE";
const S2 = "ALTER TABLE `users` ADD FULLTEXT INDEX `ft` (`note`), ALGORITHM=INPLACE, LOCK=NONE";

let env: Environment;
let requests: DesignRequest_Serialize[];
let statements: (r: DesignRequest_Serialize) => DdlStatement_Serialize[];
let serverFingerprint: string | null;
let applyCalls: { expectedFingerprint: string; previewHash: string; request: DesignRequest_Serialize }[];
let applyResult: () => GatedOutcome_Serialize<DdlApplyReport_Serialize> | Promise<GatedOutcome_Serialize<DdlApplyReport_Serialize>>;
let reloads: { table: Table_Serialize["table"]; original: Table_Serialize; draft: Table_Serialize; applied: SchemaChange_Serialize[] | null }[];
let reloadResult: () => TableDesignReload_Serialize | Promise<TableDesignReload_Serialize>;
let loads: Table_Serialize["table"][];
let loadResult: () => Table_Serialize;
let saves: EditorTab_Deserialize[][];
let saveFails: boolean;

const preview = (r: DesignRequest_Serialize): TablePreview_Serialize => {
  const list = statements(r);
  return {
    statements: list,
    issues: [],
    summary: { statements: list.length, rewrite: 0, locking: 0, data_loss: 0, requires_lock: list.filter((s) => s.requires_lock).length },
    server_fingerprint: serverFingerprint,
    preview_hash: `h-${r.lock_mode}`,
  };
};

const report = (over: Partial<DdlApplyReport_Serialize> = {}): DdlApplyReport_Serialize => ({
  executed: 2,
  total: 2,
  failure: null,
  warnings: [],
  applied: [alterNote],
  ...over,
});

const done = (value: DdlApplyReport_Serialize): GatedOutcome_Serialize<DdlApplyReport_Serialize> => ({ kind: "done", value });

const connection = (): ConnectionView_Serialize => ({
  config: {
    id: "c1",
    name: "shop",
    kind: "MySql",
    group_id: null,
    environment: env,
    read_only: false,
    endpoint: { Tcp: { host: "db", port: 3306 } },
    auth: { username: "app", method: "Password" },
    default_database: "shop",
    tls: { mode: "Prefer", ca_cert_path: null, use_rds_bundle: false, client_cert_path: null },
    ssh: null,
    timeouts: { connect_secs: 10, query_secs: null, keepalive_secs: 30 },
    options: {},
  },
  secrets: { db_password: true, ssh_password: false, ssh_key_passphrase: false, ssh_private_key: false, tls_client_key: false },
});

const design = () => useTabs.getState().tabs[0]!.design!;
const serverDesign = (tableModel: Table_Serialize, fingerprint = "f2") => ({
  table: tableModel,
  fingerprint,
  server: { product: "my_sql" as const, major: 8, minor: 0, patch: 36 },
  capabilities: start.capabilities,
});

beforeEach(async () => {
  await i18n.changeLanguage("en");
  env = "Dev";
  requests = [];
  statements = () => [stmt(S1), stmt(S2)];
  serverFingerprint = "f1";
  applyCalls = [];
  applyResult = () => done(report());
  reloads = [];
  reloadResult = () => ({ design: serverDesign(original), draft, conflicts: [] });
  loads = [];
  loadResult = () => ({ ...draft, id: "server" });
  saves = [];
  saveFails = false;
  useGatedDialogs.setState({ queue: [] });
  useSessions.getState().opened({ conn_id: "c1", server: { product: "MySQL", version: "8.0.36" }, via_tunnel: false, warnings: [] });
  mockIPC((cmd, args) => {
    const a = args as Record<string, unknown>;
    switch (cmd) {
      case "list_profiles":
        return { active: "p1", profiles: [], os_keychain_available: true };
      case "list_connections":
        return [connection()];
      case "preview_table_changes": {
        const request = a.request as DesignRequest_Serialize;
        requests.push(request);
        return preview(request);
      }
      case "apply_table_changes":
        applyCalls.push(a as (typeof applyCalls)[number]);
        return applyResult();
      case "reload_table_design":
        reloads.push(a as (typeof reloads)[number]);
        return reloadResult();
      case "load_table_model":
        loads.push(a.table as Table_Serialize["table"]);
        if (loadResult === notFound) throw { code: "db.object_not_found", params: {}, detail: null };
        return serverDesign(loadResult(), "f9");
      case "save_tabs":
        if (saveFails) throw { code: "profile.io", params: {}, detail: null };
        saves.push(a.tabs as EditorTab_Deserialize[]);
        return null;
      default:
        return null;
    }
  });
});

const notFound = (): Table_Serialize => {
  throw new Error("not found");
};

function Host() {
  const tab = useTabs((s) => s.tabs[0]);
  return (
    <>
      {tab ? <TableDesignTab tab={tab} active /> : null}
      <GatedCallHost />
    </>
  );
}

async function open(state: TableDesignState = start, extra: { restored?: boolean } = {}) {
  useTabs.setState({
    tabs: [{ id: "t1", kind: "table_design", title: "d", connId: "c1", design: state, ...extra }],
    activeId: "t1",
    profileId: "p1",
  });
  renderWithProviders(<Host />);
  await screen.findByRole("heading", { name: /^Design: / });
}

/** Opens the DDL preview section and waits for its statements. */
async function toPreview(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: t("table_design.preview_apply") }));
  return screen.findByRole("list", { name: t("table_design.statements") });
}

const applyButton = () => screen.getByRole("button", { name: t("table_design.apply") });

async function applyNow(user: ReturnType<typeof userEvent.setup>) {
  await toPreview(user);
  await waitFor(() => expect(applyButton()).toBeEnabled());
  await user.click(applyButton());
}

const deferred = <T,>() => {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => (resolve = r));
  return { promise, resolve };
};

describe("useApplyDesign", () => {
  it("applies with the state's fingerprint and the preview's hash, then loads the table again", async () => {
    const user = userEvent.setup();
    await open({ ...start, convertCharset: { charset: "utf8mb4", collation: null } });
    await applyNow(user);
    await waitFor(() => expect(loads).toHaveLength(1));
    expect(applyCalls[0]).toMatchObject({ expectedFingerprint: "f1", previewHash: "h-safe" });
    expect(loads[0]).toEqual(draft.table);
    await waitFor(() => expect(design().original?.id).toBe("server"));
    // (Task 15 re-review a) The new original comes with an empty log, isNew false and the server's table.
    expect(design()).toMatchObject({ isNew: false, applied: [], fingerprint: "f9", lockMode: "safe", table: draft.table, convertCharset: null });
    expect(design().draft.id).toBe("server");
  });

  it("apply_lock_required_offers_run_with_lock", async () => {
    const user = userEvent.setup();
    statements = (r) => [stmt(S1), stmt(S2, { requires_lock: r.lock_mode === "safe", impact: "locking" })];
    applyResult = () => ({ kind: "blocked", code: "ddl.lock_required" });
    await open();
    await applyNow(user);
    const dialog = await screen.findByRole("alertdialog", { name: t("table_design.lock_required") });
    expect(within(dialog).getByText(S2)).toBeInTheDocument();
    expect(within(dialog).queryByText(S1)).toBeNull();
    expect(design().applied).toEqual([]);
    await user.click(within(dialog).getByRole("button", { name: t("table_design.run_with_lock") }));
    expect(design().lockMode).toBe("allow_locking");
    await waitFor(() => expect(requests.at(-1)?.lock_mode).toBe("allow_locking"));
    // Nothing runs until the user applies again.
    expect(applyCalls).toHaveLength(1);
  });

  it("run with lock lasts one apply: a partial apply sets it back to safe and the next preview is safe", async () => {
    const user = userEvent.setup();
    statements = (r) => [stmt(S1), stmt(S2, { requires_lock: r.lock_mode === "safe", impact: "locking" })];
    let call = 0;
    applyResult = () =>
      ++call === 1
        ? { kind: "blocked", code: "ddl.lock_required" }
        : done(report({ executed: 1, failure: { statement_index: 1, error: { code: "db.server_error", params: {}, detail: null }, retry_with_lock: false, original_ddl: null } }));
    await open();
    await applyNow(user);
    const dialog = await screen.findByRole("alertdialog", { name: t("table_design.lock_required") });
    await user.click(within(dialog).getByRole("button", { name: t("table_design.run_with_lock") }));
    await waitFor(() => expect(requests.at(-1)?.lock_mode).toBe("allow_locking"));
    await waitFor(() => expect(applyButton()).toBeEnabled());
    await user.click(applyButton());
    await waitFor(() => expect(reloads).toHaveLength(1));
    expect(applyCalls[1]!.request.lock_mode).toBe("allow_locking");
    await waitFor(() => expect(design().lockMode).toBe("safe"));
    await waitFor(() => expect(requests.at(-1)?.lock_mode).toBe("safe"));
    expect(screen.queryByText(t("table_design.lock_on"))).toBeNull();
  });

  it("a reload sets run with lock back to safe", async () => {
    await open({ ...start, lockMode: "allow_locking" }, { restored: true });
    await waitFor(() => expect(reloads).toHaveLength(1));
    await waitFor(() => expect(design().lockMode).toBe("safe"));
    await waitFor(() => expect(requests.at(-1)?.lock_mode).toBe("safe"));
  });

  it("shows that run with lock is on, and Back to safe turns it off", async () => {
    const user = userEvent.setup();
    await open({ ...start, lockMode: "allow_locking" });
    // On the tab, and with the preview.
    expect(screen.getByText(t("table_design.lock_on"))).toBeInTheDocument();
    await toPreview(user);
    expect(screen.getAllByText(t("table_design.lock_on"))).toHaveLength(2);
    await waitFor(() => expect(requests.at(-1)?.lock_mode).toBe("allow_locking"));
    await user.click(screen.getAllByRole("button", { name: t("table_design.back_to_safe") })[1]!);
    expect(design().lockMode).toBe("safe");
    expect(screen.queryByText(t("table_design.lock_on"))).toBeNull();
    await waitFor(() => expect(requests.at(-1)?.lock_mode).toBe("safe"));
  });

  it("apply_algorithm_refused_offers_retry_and_reloads", async () => {
    const user = userEvent.setup();
    statements = (r) => (r.lock_mode === "safe" ? [stmt(S2)] : [stmt(S2.replace(", ALGORITHM=INPLACE, LOCK=NONE", ""))]);
    applyResult = () =>
      done(
        report({
          executed: 0,
          total: 1,
          applied: [],
          failure: { statement_index: 0, error: { code: "ddl.algorithm_unsupported", params: { statement: "1" }, detail: null }, retry_with_lock: true, original_ddl: null },
        }),
      );
    await open();
    await applyNow(user);
    await screen.findByText(t("errors.ddl.algorithm_unsupported", { statement: "1" }));
    await user.click(screen.getByRole("button", { name: t("table_design.run_again_with_lock") }));
    await waitFor(() => expect(reloads).toHaveLength(1));
    await waitFor(() => expect(design().lockMode).toBe("allow_locking"));
    // (Task 5 ruling) The refused statement is shown as locking whatever was predicted.
    const list = await screen.findByRole("list", { name: t("table_design.statements") });
    await within(list).findByText("ALTER TABLE `users` ADD FULLTEXT INDEX `ft` (`note`)");
    expect(within(list).getByText(t("ddl.impact.locking"))).toBeInTheDocument();
    expect(within(list).getByText(t("ddl.refused_online"))).toBeInTheDocument();
  });

  it("apply_fingerprint_mismatch_reload_shows_conflicts", async () => {
    const user = userEvent.setup();
    applyResult = () => {
      throw { code: "ddl.fingerprint_mismatch", params: { table: "users" }, detail: null };
    };
    const conflict: MergeConflict = { kind: "column", id: "c2", name: "note", reason: { kind: "changed_on_server", field: "comment", draft_value: "" } };
    reloadResult = () => ({ design: serverDesign(original), draft, conflicts: [conflict] });
    await open();
    await applyNow(user);
    await screen.findByText(t("table_design.changed_on_server"));
    expect(design().applied).toEqual([]);
    await user.click(screen.getByRole("button", { name: t("table_design.reload") }));
    await waitFor(() => expect(reloads).toHaveLength(1));
    const rows = await screen.findByRole("list", { name: t("table_design.conflicts") });
    expect(within(rows).getByText(/note/)).toBeInTheDocument();
    expect(design().fingerprint).toBe("f2");
  });

  it("shows a server change the preview found before any apply", async () => {
    const user = userEvent.setup();
    serverFingerprint = "other";
    await open();
    await toPreview(user);
    await screen.findByText(t("table_design.changed_on_server"));
    await user.click(screen.getByRole("button", { name: t("table_design.reload") }));
    await waitFor(() => expect(reloads).toHaveLength(1));
  });

  it("conflict_use_mine_restores_draft_value", async () => {
    const user = userEvent.setup();
    // The merged draft took the server's value (nullable); the user's was NOT NULL.
    const merged = { ...draft, columns: [draft.columns[0]!, { ...draft.columns[1]!, nullable: true, comment: "server" }] };
    const conflict: MergeConflict = { kind: "column", id: "c2", name: "note", reason: { kind: "changed_on_server", field: "nullable", draft_value: "NOT NULL" } };
    reloadResult = () => ({ design: serverDesign(original), draft: merged, conflicts: [conflict] });
    await open(start, { restored: true });
    const rows = await screen.findByRole("list", { name: t("table_design.conflicts") });
    expect(design().draft.columns[1]!.nullable).toBe(true);
    await user.click(within(rows).getByRole("button", { name: t("table_design.conflict.use_mine") }));
    expect(design().draft.columns[1]).toMatchObject({ nullable: false, comment: "server" });
    expect(screen.queryByRole("list", { name: t("table_design.conflicts") })).toBeNull();
  });

  const swapped = { ...original, columns: [{ ...original.columns[0]!, name: "note" }, { ...original.columns[1]!, name: "id" }] };
  const swapConflicts: MergeConflict[] = [
    { kind: "column", id: "c1", name: "note", reason: { kind: "swap_may_have_run" } },
    { kind: "column", id: "c2", name: "id", reason: { kind: "swap_may_have_run" } },
  ];

  it("conflict_swap_may_have_run_blocks_apply_until_resolved", async () => {
    const user = userEvent.setup();
    // Read again under the fingerprint the preview finds.
    reloadResult = () => ({ design: serverDesign(original, "f1"), draft: swapped, conflicts: swapConflicts });
    await open({ ...start, draft: swapped }, { restored: true });
    const rows = await screen.findByRole("list", { name: t("table_design.conflicts") });
    expect(within(rows).getAllByText(/may already have run/)).toHaveLength(2);
    await toPreview(user);
    // (Task 19 C1) The log stays unknown while the swap is open.
    expect(design().applied).toBeNull();
    expect(applyButton()).toBeDisabled();
    await user.click(screen.getByRole("button", { name: t("table_design.conflict.keep_pending") }));
    expect(screen.queryByRole("list", { name: t("table_design.conflicts") })).toBeNull();
    expect(design().applied).toEqual([]);
    await waitFor(() => expect(applyButton()).toBeEnabled());
    expect(design().draft.columns.map((c) => c.name)).toEqual(["note", "id"]);
  });

  it("conflict_drop_swap_restores_server_names", async () => {
    const user = userEvent.setup();
    const keyed = { ...swapped, primary_key: { id: "pk", name: null, columns: ["note"], unsupported: [] } };
    reloadResult = () => ({ design: serverDesign(original), draft: keyed, conflicts: swapConflicts });
    await open({ ...start, draft: keyed }, { restored: true });
    await screen.findByRole("list", { name: t("table_design.conflicts") });
    await user.click(screen.getByRole("button", { name: t("table_design.conflict.drop_swap") }));
    expect(design().draft.columns.map((c) => c.name)).toEqual(["id", "note"]);
    // Keys follow the names back.
    expect(design().draft.primary_key?.columns).toEqual(["id"]);
    expect(screen.queryByRole("list", { name: t("table_design.conflicts") })).toBeNull();
    expect(design().applied).toEqual([]);
  });

  it("swap rows survive a second reload until the user decides", async () => {
    const user = userEvent.setup();
    reloadResult = () => ({ design: serverDesign(original, "f1"), draft: swapped, conflicts: swapConflicts });
    await open({ ...start, draft: swapped }, { restored: true });
    await screen.findByRole("list", { name: t("table_design.conflicts") });
    // Something else asks for a reload (here: the table was renamed elsewhere).
    act(() => useTabs.getState().update("t1", { designStale: "renamed" }));
    await user.click(await screen.findByRole("button", { name: t("table_design.reload") }));
    await waitFor(() => expect(reloads).toHaveLength(2));
    expect(reloads[1]!.applied).toBeNull();
    const rows = await screen.findByRole("list", { name: t("table_design.conflicts") });
    expect(within(rows).getAllByText(/may already have run/)).toHaveLength(2);
    expect(design().applied).toBeNull();
    await toPreview(user);
    expect(applyButton()).toBeDisabled();
  });

  it("swap rows survive a restart", async () => {
    reloadResult = () => ({ design: serverDesign(original, "f1"), draft: swapped, conflicts: swapConflicts });
    await open({ ...start, draft: swapped }, { restored: true });
    await screen.findByRole("list", { name: t("table_design.conflicts") });
    // What autosave stored, read back by the next start.
    const stored = parseDesignState(serializeDesignState(design()))!;
    expect(stored.applied).toBeNull();
    cleanup();
    await open(stored, { restored: true });
    await waitFor(() => expect(reloads).toHaveLength(2));
    expect(reloads[1]!.applied).toBeNull();
    expect(await screen.findByRole("list", { name: t("table_design.conflicts") })).toBeInTheDocument();
  });

  it("a failed restored reload keeps Apply disabled and offers a retry", async () => {
    const user = userEvent.setup();
    let calls = 0;
    reloadResult = () => {
      if (++calls === 1) throw { code: "ddl.table_busy", params: { secs: "5" }, detail: null };
      return { design: serverDesign(original, "f1"), draft, conflicts: [] };
    };
    await open({ ...start, applied: null }, { restored: true });
    await screen.findByText(t("errors.ddl.table_busy", { secs: "5" }));
    await toPreview(user);
    expect(applyButton()).toBeDisabled();
    await screen.findByText(t("table_design.log_unknown"));
    await user.click(screen.getByRole("button", { name: t("table_design.reload") }));
    await waitFor(() => expect(design().applied).toEqual([]));
    expect(reloads.map((r) => r.applied)).toEqual([null, null]);
    await waitFor(() => expect(applyButton()).toBeEnabled());
  });

  it("partial_failure_passes_applied_log_to_reload", async () => {
    const user = userEvent.setup();
    applyResult = () =>
      done(report({ executed: 1, applied: [alterNote], failure: { statement_index: 1, error: { code: "db.server_error", params: {}, detail: "boom" }, retry_with_lock: false, original_ddl: null } }));
    await open();
    await applyNow(user);
    await waitFor(() => expect(reloads).toHaveLength(1));
    expect(reloads[0]!.applied).toEqual([alterNote]);
    await waitFor(() => expect(design().applied).toEqual([]));
  });

  it("apply_in_flight_autosaves_null_applied", async () => {
    const user = userEvent.setup();
    const pending = deferred<GatedOutcome_Serialize<DdlApplyReport_Serialize>>();
    applyResult = () => pending.promise;
    reloadResult = () => new Promise(() => {});
    await open();
    await applyNow(user);
    await waitFor(() => expect(applyCalls).toHaveLength(1));
    const stored = JSON.parse(saves.at(-1)![0]!.content) as TableDesignState;
    expect(stored.applied).toBeNull();
    await act(async () =>
      pending.resolve(
        done(report({ executed: 1, failure: { statement_index: 1, error: { code: "db.server_error", params: {}, detail: null }, retry_with_lock: false, original_ddl: null } })),
      ),
    );
    await waitFor(() => expect(reloads).toHaveLength(1));
    expect(design().applied).toEqual([alterNote]);
  });

  it("warns when the draft could not be saved before the apply, and applies anyway", async () => {
    const user = userEvent.setup();
    saveFails = true;
    await open();
    await applyNow(user);
    await screen.findByText(t("table_design.unsaved_before_apply"));
    await waitFor(() => expect(design().original?.id).toBe("server"));
  });

  it("restored_mid_apply_tab_reloads_without_log", async () => {
    await open({ ...start, applied: null }, { restored: true });
    await waitFor(() => expect(reloads).toHaveLength(1));
    expect(reloads[0]!.applied).toBeNull();
    await waitFor(() => expect(design().applied).toEqual([]));
    expect(useTabs.getState().tabs[0]!.restored).toBeFalsy();
  });

  it("unknown_outcome_report_reloads_without_log", async () => {
    const user = userEvent.setup();
    applyResult = () =>
      done(report({ executed: 0, applied: null, failure: { statement_index: 0, error: { code: "session.connection_lost", params: {}, detail: null }, retry_with_lock: false, original_ddl: null } }));
    await open();
    await applyNow(user);
    await waitFor(() => expect(reloads).toHaveLength(1));
    expect(reloads[0]!.applied).toBeNull();
  });

  it("partial_failure_reloads_and_repreviews", async () => {
    const user = userEvent.setup();
    const after = { ...original, columns: [original.columns[0]!, { ...original.columns[1]!, nullable: false }] };
    applyResult = () =>
      done(report({ executed: 1, failure: { statement_index: 1, error: { code: "db.server_error", params: {}, detail: null }, retry_with_lock: false, original_ddl: null } }));
    reloadResult = () => ({ design: serverDesign(after), draft: after, conflicts: [] });
    await open();
    await applyNow(user);
    await screen.findByText(t("table_design.partially_applied", { executed: 1, total: 2 }));
    await waitFor(() => expect(requests.at(-1)?.original).toEqual(after));
  });

  it("rolled_back_failure_is_not_partial", async () => {
    const user = userEvent.setup();
    applyResult = () =>
      done(report({ executed: 0, applied: [], failure: { statement_index: 1, error: { code: "db.server_error", params: {}, detail: "rolled back" }, retry_with_lock: false, original_ddl: null } }));
    await open();
    await applyNow(user);
    await screen.findByText(/rolled back/);
    expect(screen.queryByText(t("table_design.partially_applied", { executed: 0, total: 2 }))).toBeNull();
    expect(reloads).toHaveLength(0);
    expect(design().applied).toEqual([]);
  });

  it("shows how long a busy table was waited for", async () => {
    const user = userEvent.setup();
    applyResult = () =>
      done(report({ executed: 0, applied: [], failure: { statement_index: 0, error: { code: "ddl.table_busy", params: { secs: "5" }, detail: null }, retry_with_lock: false, original_ddl: null } }));
    await open();
    await applyNow(user);
    await screen.findByText(t("errors.ddl.table_busy", { secs: "5" }));
  });

  it("restored_design_tab_merges_on_open", async () => {
    const merged = { ...draft, columns: [...draft.columns, { ...base, id: "c9", name: "added", data_type: "int" }] };
    reloadResult = () => ({ design: serverDesign(original), draft: merged, conflicts: [] });
    await open(start, { restored: true });
    await waitFor(() => expect(reloads).toHaveLength(1));
    expect(reloads[0]).toMatchObject({ table: start.table, original, draft, applied: [] });
    await waitFor(() => expect(design().draft).toEqual(merged));
  });

  it("restored_design_tab_for_dropped_table_shows_notice", async () => {
    const user = userEvent.setup();
    reloadResult = () => {
      throw { code: "db.object_not_found", params: {}, detail: null };
    };
    await open(start, { restored: true });
    await screen.findByText(t("table_design.table_gone"));
    await user.click(screen.getByRole("button", { name: t("table_design.keep_as_new") }));
    expect(design()).toMatchObject({ isNew: true, original: null, fingerprint: "" });
    expect(screen.queryByText(t("table_design.table_gone"))).toBeNull();
  });

  it("closes a tab whose table is gone", async () => {
    const user = userEvent.setup();
    reloadResult = () => {
      throw { code: "db.object_not_found", params: {}, detail: null };
    };
    await open(start, { restored: true });
    await screen.findByText(t("table_design.table_gone"));
    await user.click(screen.getByRole("button", { name: t("common.close") }));
    expect(useTabs.getState().tabs).toHaveLength(0);
  });

  it("offers to reload or close a tab whose table was renamed elsewhere", async () => {
    const user = userEvent.setup();
    useTabs.setState({ tabs: [{ id: "t1", kind: "table_design", title: "d", connId: "c1", design: start, designStale: "renamed" }], activeId: "t1", profileId: "p1" });
    renderWithProviders(<Host />);
    await screen.findByText(t("table_design.stale_renamed"));
    await user.click(screen.getByRole("button", { name: t("table_design.reload") }));
    await waitFor(() => expect(reloads).toHaveLength(1));
    expect(useTabs.getState().tabs[0]!.designStale).toBeUndefined();
  });

  it("clears a conversion that ran", async () => {
    const user = userEvent.setup();
    const convert: SchemaChange_Serialize = {
      kind: "alter_table",
      table: original.table,
      has_rows: true,
      change: { kind: "convert_charset", charset: "utf8mb4", collation: null, affected_columns: [] },
      group: null,
    };
    applyResult = () =>
      done(report({ executed: 1, applied: [convert], failure: { statement_index: 1, error: { code: "db.server_error", params: {}, detail: null }, retry_with_lock: false, original_ddl: null } }));
    reloadResult = () => new Promise(() => {});
    await open({ ...start, convertCharset: { charset: "utf8mb4", collation: null } });
    await applyNow(user);
    await waitFor(() => expect(reloads).toHaveLength(1));
    expect(design().convertCharset).toBeNull();
  });

  it("keeps a conversion after a reload without a log", async () => {
    // (Task 19 M2) Only the log or the user clears it: re-offering is visible and gated.
    const converted = { ...original, options: { ...original.options, charset: "utf8mb4", collation: "utf8mb4_0900_ai_ci" } };
    reloadResult = () => ({ design: serverDesign(converted), draft: converted, conflicts: [] });
    await open({ ...start, applied: null, convertCharset: { charset: "utf8mb4", collation: null } }, { restored: true });
    await waitFor(() => expect(design().applied).toEqual([]));
    expect(design().convertCharset).toEqual({ charset: "utf8mb4", collation: null });
  });

  const newDraft: Table_Serialize = { ...draft, id: "n", table: { database: "shop", schema: null, name: "fresh" } };
  const newState: TableDesignState = { ...start, table: { ...newDraft.table, name: "" }, isNew: true, original: null, draft: newDraft, fingerprint: "" };

  it("reloads a new table whose first apply was interrupted against the created table", async () => {
    // The server names its elements as the draft did, under ids of its own.
    loadResult = () => ({ ...newDraft, id: "s", columns: newDraft.columns.map((c) => ({ ...c, id: `s-${c.id}` })) });
    reloadResult = () => ({ design: serverDesign({ ...newDraft, id: "n" }), draft: newDraft, conflicts: [] });
    await open({ ...newState, applied: null }, { restored: true });
    await waitFor(() => expect(reloads).toHaveLength(1));
    expect(loads[0]).toEqual(newDraft.table);
    // The created table is the original, under the draft's ids, so the merge keeps them.
    expect(reloads[0]!.original.columns.map((c) => c.id)).toEqual(["c1", "c2"]);
    expect(reloads[0]!.draft).toEqual(newDraft);
    await waitFor(() => expect(design()).toMatchObject({ isNew: false, applied: [] }));
  });

  it("gives an unnamed primary key the server's name when a new table is read as created", async () => {
    loadResult = () => ({ ...newDraft, id: "s", primary_key: { ...newDraft.primary_key!, id: "spk", name: "fresh_pkey" } });
    reloadResult = () => ({ design: serverDesign(newDraft), draft: newDraft, conflicts: [] });
    await open({ ...newState, applied: null }, { restored: true });
    await waitFor(() => expect(reloads).toHaveLength(1));
    expect(reloads[0]!.original.primary_key).toMatchObject({ id: "pk", name: "fresh_pkey" });
    expect(reloads[0]!.draft.primary_key).toMatchObject({ id: "pk", name: "fresh_pkey" });
  });

  it("keeps a new table new when its interrupted apply created nothing", async () => {
    loadResult = notFound;
    await open({ ...newState, applied: null }, { restored: true });
    await waitFor(() => expect(loads).toHaveLength(1));
    await waitFor(() => expect(design().applied).toEqual([]));
    expect(design()).toMatchObject({ isNew: true, original: null });
    expect(reloads).toHaveLength(0);
  });

  it("asks for confirmation on Prod, showing each statement's impact", async () => {
    const user = userEvent.setup();
    env = "Prod";
    let call = 0;
    applyResult = () =>
      ++call === 1
        ? {
            kind: "needs_confirmation",
            token: "tok",
            items: [
              {
                statement_index: 0,
                sql_preview: S1,
                reason: { kind: "prod_write" },
                type_name: null,
                ddl: { impact: "rewrite", data_loss: false, explain_key: "mysql_column_not_null", params: { column: "note" } },
              },
            ],
          }
        : done(report());
    await open();
    await applyNow(user);
    const dialog = await screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
    expect(within(dialog).getByText(t("ddl.impact.rewrite"))).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: t("safety.confirm.confirm") }));
    await waitFor(() => expect(loads).toHaveLength(1));
    expect(applyCalls.map((c) => (c as unknown as { confirmToken: string | null }).confirmToken)).toEqual([null, "tok"]);
  });

  it("the confirmation after Run again with lock shows the refused statement as locking, also after a cancel", async () => {
    const user = userEvent.setup();
    env = "Prod";
    const bare = S2.replace(", ALGORITHM=INPLACE, LOCK=NONE", "");
    statements = (r) => (r.lock_mode === "safe" ? [stmt(S2)] : [stmt(bare)]);
    const refusedReport = done(
      report({
        executed: 0,
        total: 1,
        applied: [],
        failure: { statement_index: 0, error: { code: "ddl.algorithm_unsupported", params: { statement: "1" }, detail: null }, retry_with_lock: true, original_ddl: null },
      }),
    );
    const confirm: GatedOutcome_Serialize<DdlApplyReport_Serialize> = {
      kind: "needs_confirmation",
      token: "tok",
      items: [{ statement_index: 0, sql_preview: bare, reason: { kind: "prod_write" }, type_name: null, ddl: { impact: "in_place", data_loss: false, explain_key: "mysql_add_index", params: { index: "ft" } } }],
    };
    let call = 0;
    reloadResult = () => ({ design: serverDesign(original, "f1"), draft, conflicts: [] });
    // First apply: confirmed, then refused online. Later applies ask again.
    applyResult = () => (++call === 1 ? confirm : call === 2 ? refusedReport : confirm);
    await open();
    await applyNow(user);
    let dialog = await screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
    expect(within(dialog).getByText(t("ddl.impact.in_place"))).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: t("safety.confirm.confirm") }));
    await user.click(await screen.findByRole("button", { name: t("table_design.run_again_with_lock") }));
    await waitFor(() => expect(design().lockMode).toBe("allow_locking"));
    await waitFor(() => expect(applyButton()).toBeEnabled());
    await user.click(applyButton());
    dialog = await screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
    expect(within(dialog).getByText(t("ddl.impact.locking"))).toBeInTheDocument();
    expect(within(dialog).getByText(t("ddl.refused_online"))).toBeInTheDocument();
    expect(within(dialog).queryByText(t("ddl.impact.in_place"))).toBeNull();
    await user.click(within(dialog).getByRole("button", { name: t("common.cancel") }));
    // The preview keeps the marker, and the next confirmation shows it again.
    const list = await screen.findByRole("list", { name: t("table_design.statements") });
    expect(within(list).getByText(t("ddl.impact.locking"))).toBeInTheDocument();
    await waitFor(() => expect(applyButton()).toBeEnabled());
    await user.click(applyButton());
    dialog = await screen.findByRole("alertdialog", { name: t("safety.confirm.title") });
    expect(within(dialog).getByText(t("ddl.impact.locking"))).toBeInTheDocument();
  });
});
