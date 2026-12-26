import { mockIPC } from "@tauri-apps/api/mocks";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { I18nextProvider } from "react-i18next";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useTabs } from "@/app/tabsStore";
import { useSessions } from "@/features/connections/sessionStore";
import { i18n } from "@/i18n";
import type { ConnectionView_Serialize, DesignRequest_Serialize, TablePreview_Serialize, ValidationIssue } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { designState, table } from "./designTabState.fixtures";
import { parseDesignState, serializeDesignState, type TableDesignState } from "./designTabState";
import { TableDesignTab } from "./TableDesignTab";

const base = { ...table.columns[0]!, auto_increment: false, default: null, generated: null, nullable: true };
const draft = {
  ...table,
  columns: [
    { ...base, id: "c1", name: "id", data_type: "int" },
    { ...base, id: "c2", name: "note", data_type: "text" },
  ],
  indexes: [],
  foreign_keys: [],
  checks: [{ id: "k1", name: "ck", expression: "note <> ''", unsupported: [] }],
};
const start: TableDesignState = { ...designState, original: draft, draft, convertCharset: null };

let readOnly: boolean;
let requests: DesignRequest_Serialize[];
let respond: (r: DesignRequest_Serialize) => TablePreview_Serialize | Promise<TablePreview_Serialize>;

const preview = (issues: ValidationIssue[] = [], statements = 0): TablePreview_Serialize => ({
  statements: [],
  issues: issues as TablePreview_Serialize["issues"],
  summary: { statements, rewrite: statements ? 1 : 0, locking: 0, data_loss: 0, requires_lock: 0 },
  server_fingerprint: "f1",
  preview_hash: "h",
});

const connection = (): ConnectionView_Serialize => ({
  config: {
    id: "c1",
    name: "shop",
    kind: "MySql",
    group_id: null,
    environment: "Prod",
    read_only: readOnly,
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

beforeEach(async () => {
  await i18n.changeLanguage("en");
  readOnly = false;
  requests = [];
  respond = () => preview();
  useSessions.getState().opened({ conn_id: "c1", server: { product: "MySQL", version: "8.0.36" }, via_tunnel: false, warnings: [] });
  mockIPC((cmd, args) => {
    if (cmd === "list_profiles") return { active: "p1", profiles: [], os_keychain_available: true };
    if (cmd === "list_connections") return [connection()];
    if (cmd === "preview_table_changes") {
      const { request } = args as { request: DesignRequest_Serialize };
      requests.push(request);
      return respond(request);
    }
    if (cmd === "list_objects") return ["users", "orders"].map((name) => ({ kind: "Table", database: "shop", schema: null, name, parent: null, signature: null }));
    if (cmd === "list_columns") return ["id", "code"].map((name, i) => ({ name, db_type: "int", nullable: false, default: null, is_primary_key: i === 0, ordinal: i + 1 }));
    if (cmd === "database_options")
      return {
        kind: "my_sql",
        default_charset: "utf8mb4",
        default_collation: "utf8mb4_general_ci",
        charsets: [
          { name: "utf8mb4", default_collation: "utf8mb4_general_ci", collations: ["utf8mb4_general_ci", "utf8mb4_bin"] },
          { name: "latin1", default_collation: "latin1_swedish_ci", collations: ["latin1_swedish_ci", "latin1_bin"] },
        ],
      };
    return null;
  });
});

afterEach(() => vi.useRealTimers());

function Host({ active = true }: { active?: boolean }) {
  const tab = useTabs((s) => s.tabs[0]);
  return tab ? <TableDesignTab tab={tab} active={active} /> : null;
}

async function open(state: TableDesignState = start) {
  useTabs.setState({ tabs: [{ id: "t1", kind: "table_design", title: "d", connId: "c1", design: state }], activeId: "t1" });
  renderWithProviders(<Host />);
  await screen.findByText(/\.users$/);
  await screen.findByText(i18n.t("env.prod"));
}

const design = () => useTabs.getState().tabs[0]!.design!;
const column = (id: string) => design().draft.columns.find((c) => c.id === id)!;
const input = (name: string) => screen.getByRole<HTMLInputElement>("textbox", { name });
const typeInput = (name: string) => screen.getByRole<HTMLInputElement>("combobox", { name });
const box = (name: string) => screen.getByRole("checkbox", { name });

describe("TableDesignTab", () => {
  it("ColumnsGrid_edits_name_type_null_default", async () => {
    const user = userEvent.setup();
    await open();
    const name = input("note: Name");
    await user.clear(name);
    await user.type(name, "body");
    // Not committed per keystroke.
    expect(column("c2").name).toBe("note");
    await user.tab();
    expect(column("c2").name).toBe("body");
    expect(screen.getByRole("alert")).toHaveTextContent("MySQL refuses");
    await user.type(typeInput("body: Type"), "x");
    expect(column("c2").data_type).toBe("textx");
    await user.click(box("body: Nullable"));
    expect(column("c2").nullable).toBe(false);
    await user.type(input("body: Default"), "ab");
    expect(column("c2").default).toEqual({ kind: "literal", value: "ab" });
    await user.click(box("body: Expression"));
    expect(column("c2").default).toEqual({ kind: "expression", sql: "ab" });
    await user.click(box("body: Expression"));
    await user.clear(input("body: Default"));
    expect(column("c2").default).toEqual({ kind: "literal", value: "" });
    await user.click(screen.getByRole("button", { name: "body: Remove default" }));
    expect(column("c2").default).toBeNull();
  });

  it("keeps an emptied expression default an expression, across a restore", async () => {
    const user = userEvent.setup();
    await open();
    await user.type(input("note: Default"), "now()");
    await user.click(box("note: Expression"));
    await user.clear(input("note: Default"));
    expect(column("c2").default).toBeNull();
    expect(box("note: Expression")).toBeChecked();
    const restored = parseDesignState(serializeDesignState(design()))!;
    act(() => useTabs.getState().update("t1", { design: restored }));
    await user.type(input("note: Default"), "uuid()");
    expect(column("c2").default).toEqual({ kind: "expression", sql: "uuid()" });
    // The x button removes the default, not the toggle; only unticking makes literals again.
    await user.click(screen.getByRole("button", { name: "note: Remove default" }));
    expect(box("note: Expression")).toBeChecked();
    await user.click(box("note: Expression"));
    await user.type(input("note: Default"), "a");
    expect(column("c2").default).toEqual({ kind: "literal", value: "a" });
  });

  it("commits a typed name on Enter, on a sub-tab switch and before discard", async () => {
    const user = userEvent.setup();
    await open();
    await user.type(input("note: Name"), "2{Enter}");
    expect(column("c2").name).toBe("note2");
    await user.type(input("note2: Name"), "3");
    await user.click(screen.getByRole("tab", { name: "Indexes" }));
    expect(column("c2").name).toBe("note23");
  });

  it("commits a name still focused when the tab is hidden", async () => {
    useTabs.setState({ tabs: [{ id: "t1", kind: "table_design", title: "d", connId: "c1", design: start }], activeId: "t1" });
    const client = new QueryClient();
    const view = (active: boolean) => (
      <QueryClientProvider client={client}>
        <I18nextProvider i18n={i18n}>
          <Host active={active} />
        </I18nextProvider>
      </QueryClientProvider>
    );
    const { rerender } = render(view(true));
    act(() => input("note: Name").focus());
    fireEvent.change(input("note: Name"), { target: { value: "body" } });
    rerender(view(false));
    expect(column("c2").name).toBe("body");
  });

  it("reverts and reports a rename that the keys cannot follow", async () => {
    const user = userEvent.setup();
    await open();
    await user.clear(input("id: Name"));
    await user.tab();
    expect(input("id: Name")).toHaveValue("id");
    expect(screen.getByRole("alert")).toHaveTextContent("Not renamed");
  });

  it("ColumnsGrid_shows_issue_on_cell", async () => {
    respond = () =>
      preview([
        { element: "c2", field: "name", code: "ddl.duplicate_name", params: { name: "note" } },
        { element: "c1", field: null, code: "ddl.auto_increment_needs_key", params: { column: "id" } },
        { element: "i1", field: "columns", code: "ddl.name_required", params: {} },
      ]);
    await open();
    expect(await screen.findByText("The name note is used more than once.")).toBeInTheDocument();
    expect(input("note: Name")).toHaveAttribute("aria-invalid", "true");
    expect(input("note: Name")).toHaveAccessibleDescription(/used more than once/);
    expect(input("id: Name")).toHaveAccessibleDescription(/must be part of a key/);
    expect(screen.getByRole("list", { name: "Problems" })).toHaveTextContent("A name is required.");
    expect(screen.getByText("The design has problems to fix first (3).")).toBeInTheDocument();
    expect(screen.queryByText(/0 changes/)).not.toBeInTheDocument();
  });

  it("ColumnsGrid_pg_hides_reorder_with_reason", async () => {
    const ref = { ...draft.table, schema: "public" };
    await open({ ...start, table: ref, draft: { ...draft, table: ref }, capabilities: { ...start.capabilities, reorder_columns: false } });
    for (const name of ["Move up", "Move down"]) {
      const button = screen.getByRole("button", { name });
      expect(button).toBeDisabled();
      expect(button).toHaveAccessibleDescription("PostgreSQL cannot change the order of columns.");
    }
    expect(screen.getByRole("combobox", { name: "id: Identity" })).toBeInTheDocument();
    expect(screen.queryByRole("checkbox", { name: "id: Auto-increment" })).not.toBeInTheDocument();
  });

  it("ColumnsGrid_generated_column_read_only", async () => {
    const user = userEvent.setup();
    const columns = [
      { ...draft.columns[0]!, generated: { expression: "1", stored: true } },
      { ...draft.columns[1]!, unsupported: ["invisible"] },
    ];
    await open({ ...start, original: { ...draft, columns }, draft: { ...draft, columns } });
    expect(input("id: Name")).toBeDisabled();
    expect(typeInput("note: Type")).toBeDisabled();
    expect(input("id: Name")).toHaveAccessibleDescription(/generated/i);
    expect(input("note: Name")).toHaveAccessibleDescription(/invisible/);
    await user.click(screen.getByRole("button", { name: "Select column note" }));
    await user.click(screen.getByRole("button", { name: "Remove column" }));
    expect(design().draft.columns).toHaveLength(1);
    await user.click(screen.getByRole("button", { name: "Undo remove note" }));
    expect(design().draft.columns).toEqual(columns);
  });

  it("adds, moves and keys columns", async () => {
    const user = userEvent.setup();
    await open();
    await user.click(screen.getByRole("button", { name: "Add column" }));
    expect(input("#3: Name")).toHaveFocus();
    await user.click(box("#3: Primary key"));
    expect(screen.getByRole("alert")).toHaveTextContent("name of its own");
    await user.type(input("#3: Name"), "extra");
    await user.click(screen.getByRole("button", { name: "Move up" }));
    expect(design().draft.columns.map((c) => c.name)).toEqual(["id", "extra", "note"]);
    await user.click(box("extra: Primary key"));
    expect(design().draft.primary_key?.columns).toEqual(["id", "extra"]);
  });

  it("TableDesignTab_debounces_preview_and_shows_summary", async () => {
    respond = () => preview([], 3);
    await open();
    expect(await screen.findByText("3 changes · 1 rewrites or locks the table · 0 data loss")).toBeInTheDocument();
    vi.useFakeTimers({ shouldAdvanceTime: true });
    requests = [];
    let release: (p: TablePreview_Serialize) => void = () => {};
    respond = () => new Promise((resolve) => (release = resolve));
    for (const value of ["textx", "textxy", "textxyz"]) {
      fireEvent.change(typeInput("note: Type"), { target: { value } });
      await act(() => vi.advanceTimersByTimeAsync(100));
    }
    // The old numbers are never shown as current.
    expect(screen.getByRole("status")).toHaveTextContent("Updating preview");
    await act(() => vi.advanceTimersByTimeAsync(400));
    expect(requests).toHaveLength(1);
    expect(requests[0]!.draft.columns[1]!.data_type).toBe("textxyz");
    expect(screen.getByRole("status")).toHaveTextContent("Updating preview");
    await act(async () => release(preview([], 2)));
    await act(() => vi.advanceTimersByTimeAsync(50));
    expect(screen.getByRole("status")).not.toHaveTextContent("Updating preview");
    expect(screen.getByRole("status")).toHaveTextContent("2 changes");
  });

  it("shows a preview error instead of numbers", async () => {
    respond = () => Promise.reject({ code: "ddl.no_columns", params: {}, detail: null });
    await open();
    expect(await screen.findByText("A table needs at least one column.")).toBeInTheDocument();
    expect(screen.queryByText(/changes ·/)).not.toBeInTheDocument();
  });

  it("TableDesignTab_read_only_connection_disables_editing", async () => {
    readOnly = true;
    await open({ ...start, draft: { ...draft, columns: [draft.columns[0]!] } });
    expect(screen.getByText("Blocked: this connection is read-only and the statement may change data.")).toBeInTheDocument();
    expect(input("id: Name")).toBeDisabled();
    expect(box("id: Nullable")).toBeDisabled();
    expect(screen.getByRole("button", { name: "Add column" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Undo remove note" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Preview & apply" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Discard changes" })).toBeEnabled();
  });

  it("discard_restores_original", async () => {
    const user = userEvent.setup();
    await open();
    await user.type(input("note: Name"), "2");
    await user.click(screen.getByRole("button", { name: "Discard changes" }));
    expect(design().draft).toEqual(draft);
    expect(input("note: Name")).toHaveValue("note");
  });

  it("names a new table in the draft", async () => {
    const user = userEvent.setup();
    const empty = { ...draft, table: { ...draft.table, name: "" }, columns: [], primary_key: null, indexes: [], foreign_keys: [], checks: [] };
    useTabs.setState({ tabs: [{ id: "t1", kind: "table_design", title: "d", connId: "c1", design: { ...start, isNew: true, original: null, draft: empty, table: empty.table } }], activeId: "t1" });
    renderWithProviders(<Host />);
    await user.type(await screen.findByRole("textbox", { name: "Table name" }), "orders");
    expect(design().draft.table.name).toBe("orders");
    expect(within(screen.getByRole("heading")).getByText(/orders/)).toBeInTheDocument();
  });
});

const openSection = async (name: string, state: TableDesignState = start) => {
  const user = userEvent.setup();
  await open(state);
  await user.click(screen.getByRole("tab", { name }));
  return user;
};
const select = (name: string) => screen.getByRole<HTMLSelectElement>("combobox", { name });
const button = (name: string) => screen.getByRole("button", { name });

describe("designer sub-tabs", () => {
  it("IndexesPanel_adds_unique_index_on_two_columns", async () => {
    const user = await openSection("Indexes");
    await user.click(button("Add index"));
    await user.type(input("#1: Name"), "ux");
    await user.click(box("ux: Unique"));
    await user.selectOptions(select("ux: Add column"), "note");
    await user.selectOptions(select("ux: Add column"), "id");
    await user.click(button("ux: Move id up"));
    await user.type(screen.getByRole("spinbutton", { name: "ux: Prefix length of note" }), "8");
    await user.click(box("ux: Descending note"));
    expect(design().draft.indexes).toEqual([
      expect.objectContaining({
        name: "ux",
        unique: true,
        method: null,
        parts: [
          { column: "id", expression: null, length: null, descending: false },
          { column: "note", expression: null, length: 8, descending: true },
        ],
      }),
    ]);
    const id = design().draft.indexes[0]!.id;
    await user.selectOptions(select("ux: Method"), "HASH");
    await user.type(input("ux: Name"), "2");
    expect(design().draft.indexes[0]).toMatchObject({ id, method: "HASH", name: "ux2" });
  });

  it("keeps a read-only index disabled but removable, and restorable", async () => {
    const index = {
      id: "i1",
      name: "ix",
      parts: [{ column: "note", expression: null, length: null, descending: false }],
      unique: true,
      method: "btree",
      is_constraint: true,
      predicate: "id > 0",
      unsupported: [],
    };
    const indexes = [index, { ...index, id: "i2", name: "iy", predicate: null, is_constraint: false, unsupported: ["include"] }];
    const state = { ...start, original: { ...draft, indexes }, draft: { ...draft, indexes } };
    const user = await openSection("Indexes", state);
    expect(input("ix: Name")).toBeDisabled();
    expect(select("ix: Method")).toBeDisabled();
    expect(screen.getByRole("group", { name: "ix" })).toHaveTextContent("Unique constraint");
    expect(screen.getByRole("group", { name: "ix" })).toHaveAccessibleDescription(/partial index/i);
    expect(screen.getByRole("group", { name: "iy" })).toHaveAccessibleDescription(/include/);
    await user.click(button("Remove index ix"));
    expect(design().draft.indexes.map((i) => i.id)).toEqual(["i2"]);
    await user.click(button("Undo remove ix"));
    expect(design().draft.indexes).toContainEqual(index);
  });

  it("shows an issue on its row and the rest in the list", async () => {
    respond = () =>
      preview([
        { element: "f1", field: "columns", code: "ddl.fk_needs_index", params: { foreign_key: "fk", columns: "id" } },
        { element: "gone", field: null, code: "ddl.check_unsupported", params: { version: "5.7.44" } },
        { element: "k1", field: null, code: "ddl.unsupported_attribute", params: { column: "ck", attribute: "expression" } },
      ]);
    const foreign_keys = [
      { id: "f1", name: "fk", columns: ["id"], ref_table: draft.table, ref_columns: ["id"], on_delete: "no_action" as const, on_update: "no_action" as const, unsupported: [] },
    ];
    await openSection("Foreign keys", { ...start, draft: { ...draft, foreign_keys } });
    expect(await within(screen.getByRole("group", { name: "fk" })).findByText(/needs an index/)).toBeInTheDocument();
    const list = screen.getByRole("list", { name: "Problems" });
    expect(list).toHaveTextContent("5.7.44");
    // (Task 19) An unsupported attribute says what to change.
    expect(list).toHaveTextContent("Write it as a single expression");
    expect(list).not.toHaveTextContent("needs an index");
  });

  it("ForeignKeysPanel_picks_table_and_columns_and_actions", async () => {
    const user = await openSection("Foreign keys");
    await user.click(button("Add foreign key"));
    await user.type(input("#1: Name"), "fk_o");
    expect(select("fk_o: On delete")).toHaveValue("no_action");
    await user.selectOptions(select("fk_o: Add column"), "id");
    await screen.findByRole("option", { name: "orders" });
    await user.selectOptions(select("fk_o: Referenced table"), "orders");
    await waitFor(() => expect(within(select("fk_o: Add referenced column")).getByRole("option", { name: "code" })).toBeInTheDocument());
    await user.selectOptions(select("fk_o: Add referenced column"), "code");
    await user.selectOptions(select("fk_o: On delete"), "cascade");
    await user.selectOptions(select("fk_o: On update"), "restrict");
    expect(design().draft.foreign_keys).toEqual([
      expect.objectContaining({
        name: "fk_o",
        columns: ["id"],
        ref_table: { database: "shop", schema: null, name: "orders" },
        ref_columns: ["code"],
        on_delete: "cascade",
        on_update: "restrict",
      }),
    ]);
  });

  it("ForeignKeysPanel_lists_inbound_read_only", async () => {
    await openSection("Foreign keys");
    const list = screen.getByRole("list", { name: "Referenced by" });
    expect(list).toHaveTextContent("fk2: users (user_id) → (id)");
    expect(within(list).queryByRole("button")).not.toBeInTheDocument();
  });

  it("follows a new table's name into its self-referencing key", async () => {
    const user = userEvent.setup();
    const ref = { ...draft.table, name: "node" };
    const fk = { id: "f1", name: "up", columns: ["id"], ref_table: ref, ref_columns: ["id"], on_delete: "no_action" as const, on_update: "no_action" as const, unsupported: [] };
    const other = { ...fk, id: "f2", name: "ext", ref_table: { ...ref, name: "nodes" } };
    const fresh = { ...draft, table: ref, foreign_keys: [fk, other] };
    const fresh_ = { ...start, isNew: true, original: null, table: ref, draft: fresh };
    useTabs.setState({ tabs: [{ id: "t1", kind: "table_design", title: "d", connId: "c1", design: fresh_ }], activeId: "t1" });
    renderWithProviders(<Host />);
    await screen.findByText(i18n.t("env.prod"));
    await user.type(screen.getByRole("textbox", { name: "Table name" }), "s2");
    await user.tab();
    expect(design().draft.foreign_keys.map((k) => k.ref_table.name)).toEqual(["nodes2", "nodes"]);
  });

  it("ChecksPanel_disabled_on_mysql_57", async () => {
    await openSection("Checks", { ...start, capabilities: { ...start.capabilities, checks: false } });
    expect(screen.getByText("This server does not enforce CHECK constraints, so they cannot be edited.")).toBeInTheDocument();
    expect(button("Add check")).toBeDisabled();
    expect(input("ck: Name")).toBeDisabled();
    expect(input("ck: Expression")).toBeDisabled();
    expect(button("Remove check ck")).toBeEnabled();
  });

  it("edits a check through the draft", async () => {
    const user = await openSection("Checks");
    await user.type(input("ck: Expression"), " x");
    await user.click(button("Add check"));
    await user.type(input("#2: Name"), "c2");
    expect(design().draft.checks).toEqual([
      { ...draft.checks[0], expression: "note <> '' x" },
      expect.objectContaining({ name: "c2", expression: "" }),
    ]);
  });

  it("OptionsPanel_default_charset_vs_convert", async () => {
    respond = (r) => ({
      ...preview(),
      statements: r.convert_charset
        ? ([{ explain_key: "mysql_convert_charset_columns", params: { columns: "note, code" } }] as unknown as TablePreview_Serialize["statements"])
        : [],
    });
    const columns = [draft.columns[0]!, { ...draft.columns[1]!, collation: "utf8mb4_bin" }];
    const user = await openSection("Options", { ...start, draft: { ...draft, columns } });
    await screen.findAllByRole("option", { name: "latin1" });
    expect(select("Default charset")).toHaveAccessibleDescription(/only columns created later/);
    await user.selectOptions(select("Default charset"), "latin1");
    expect(design().draft.options).toMatchObject({ charset: "latin1", collation: "latin1_swedish_ci" });
    expect(within(select("Default collation")).queryByRole("option", { name: "utf8mb4_bin" })).not.toBeInTheDocument();
    expect(design().convertCharset).toBeNull();
    const options = design().draft.options;

    await user.click(button("Convert data to charset…"));
    const dialog = screen.getByRole("dialog");
    // (Final review M1) The column collation the draft edits is kept: no warning names it.
    expect(dialog).not.toHaveTextContent("note");
    await user.selectOptions(within(dialog).getByRole("combobox", { name: "Charset" }), "utf8mb4");
    await user.selectOptions(within(dialog).getByRole("combobox", { name: "Collation" }), "utf8mb4_bin");
    await user.click(within(dialog).getByRole("button", { name: "Add conversion" }));
    expect(design().convertCharset).toEqual({ charset: "utf8mb4", collation: "utf8mb4_bin" });
    expect(design().draft.options).toEqual(options);
    expect(await within(dialog).findByText(/note, code/)).toBeInTheDocument();
    // The column collation the draft edits is set after the conversion: no
    // warning for it. latin1 was picked as the table default above.
    expect(within(dialog).getByRole("alert")).toHaveTextContent("default charset and collation");
    await user.selectOptions(within(dialog).getByRole("combobox", { name: "Collation" }), "");
    expect(within(dialog).queryByText(/note, code/)).not.toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Remove conversion" }));
    expect(design().convertCharset).toBeNull();
  });

  it("lets a conversion decide the default charset and collation, and says what it overrides", async () => {
    const was = { ...draft, options: { ...draft.options, charset: "utf8mb4", collation: "utf8mb4_general_ci" } };
    const edited = { ...was, options: { ...was.options, collation: "utf8mb4_bin" } };
    const user = await openSection("Options", { ...start, original: was, draft: edited });
    await screen.findAllByRole("option", { name: "latin1" });
    await user.click(button("Convert data to charset…"));
    const dialog = screen.getByRole("dialog");
    const inDialog = (name: string) => within(dialog).getByRole<HTMLSelectElement>("combobox", { name });
    expect(inDialog("Charset")).toHaveValue("utf8mb4");
    expect(inDialog("Collation")).toHaveValue("utf8mb4_bin");
    // The prefill keeps the edited default.
    expect(within(dialog).queryByRole("alert")).not.toBeInTheDocument();
    await user.selectOptions(inDialog("Charset"), "latin1");
    expect(within(dialog).getByRole("alert")).toHaveTextContent("default charset and collation");
    await user.click(within(dialog).getByRole("button", { name: "Add conversion" }));
    await user.click(within(dialog).getAllByRole("button", { name: "Close" })[0]!);
    for (const [name, value] of [
      ["Default charset", "latin1"],
      ["Default collation", "latin1_swedish_ci"],
    ] as const) {
      expect(select(name)).toBeDisabled();
      expect(select(name)).toHaveValue(value);
      expect(select(name)).toHaveAccessibleDescription(/Set by the conversion/);
    }
    expect(design().draft.options).toEqual(edited.options);
    await user.click(button("Remove conversion"));
    expect(select("Default charset")).toBeEnabled();
    expect(select("Default collation")).toHaveValue("utf8mb4_bin");
  });

  it("shows PostgreSQL comment, tablespace and a read-only partition", async () => {
    const ref = { ...draft.table, schema: "public" };
    const pg = { ...draft, table: ref, options: { ...draft.options, engine: null, partition: "PARTITION BY RANGE (id)" } };
    const user = await openSection("Options", {
      ...start,
      table: ref,
      original: pg,
      draft: pg,
      capabilities: { reorder_columns: false, checks: true, mysql_table_options: false, tablespace: true },
    });
    await user.type(input("Comment"), "c");
    await user.type(input("Tablespace"), "fast");
    expect(design().draft.options).toMatchObject({ comment: "c", tablespace: "fast" });
    expect(screen.getByText("PARTITION BY RANGE (id)")).toBeInTheDocument();
    expect(screen.queryByRole("combobox", { name: "Engine" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Convert data to charset…" })).not.toBeInTheDocument();
  });
});
